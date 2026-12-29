//! The socket of a client in a browser, over the `WebSocket` of the page.

use super::{ClientError, MAX_MESSAGE_SIZE};
use crate::{CloseReason, Frame, SUBPROTOCOL, TOKEN_SUBPROTOCOL_PREFIX};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use tokio::sync::mpsc;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{BinaryType, CloseEvent, Event, MessageEvent, WebSocket};

/// Messages that wait for `recv`. A page that falls further behind is disconnected, because the
/// browser would keep receiving without a limit.
const QUEUE: usize = 1024;

pub(super) struct Socket {
    socket: WebSocket,
    events: mpsc::Receiver<SocketEvent>,
    state: Rc<State>,
    _on_open: Closure<dyn FnMut(Event)>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

enum SocketEvent {
    Open,
    Frame(Frame),
}

struct State {
    /// Taken when the socket closes, which ends `events` after what is still queued.
    events: RefCell<Option<mpsc::Sender<SocketEvent>>>,
    closed: Cell<Option<CloseReason>>,
}

impl State {
    fn push(&self, socket: &WebSocket, event: SocketEvent) {
        let events = self.events.borrow();
        let Some(sender) = events.as_ref() else {
            return;
        };
        let queued = sender.try_send(event).is_ok();
        drop(events);
        if !queued {
            self.end(CloseReason::Lost);
            let _ = socket.close();
        }
    }

    fn end(&self, reason: CloseReason) {
        // The first reason is the cause, and a later one only its result.
        if self.closed.get().is_none() {
            self.closed.set(Some(reason));
        }
        self.events.borrow_mut().take();
    }
}

impl Socket {
    pub(super) async fn open(url: &str, token: Option<&str>) -> Result<Self, ClientError> {
        let protocols = js_sys::Array::of1(&JsValue::from_str(SUBPROTOCOL));
        if let Some(token) = token {
            // A page cannot set headers on a WebSocket. The browser refuses a token with
            // characters that a protocol name cannot have.
            protocols.push(&JsValue::from_str(&format!(
                "{TOKEN_SUBPROTOCOL_PREFIX}{token}"
            )));
        }
        let socket = WebSocket::new_with_str_sequence(url, &protocols).map_err(|_| {
            if token.is_some() {
                ClientError::InvalidToken
            } else {
                ClientError::InvalidUrl(url.to_string())
            }
        })?;
        socket.set_binary_type(BinaryType::Arraybuffer);

        let (sender, events) = mpsc::channel(QUEUE);
        let state = Rc::new(State {
            events: RefCell::new(Some(sender)),
            closed: Cell::new(None),
        });

        let on_open = Closure::<dyn FnMut(Event)>::new({
            let (state, socket) = (state.clone(), socket.clone());
            move |_| state.push(&socket, SocketEvent::Open)
        });
        socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let on_message = Closure::<dyn FnMut(MessageEvent)>::new({
            let (state, socket) = (state.clone(), socket.clone());
            move |event: MessageEvent| match frame(&event.data()) {
                Some(frame) => state.push(&socket, SocketEvent::Frame(frame)),
                None => {
                    state.end(CloseReason::Unreadable);
                    let _ = socket.close();
                }
            }
        });
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        // An error event says nothing, and a close event always follows it.
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new({
            let state = state.clone();
            move |event: CloseEvent| state.end(CloseReason::from_code(event.code()))
        });
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        let mut opened = Self {
            socket,
            events,
            state,
            _on_open: on_open,
            _on_message: on_message,
            _on_close: on_close,
        };
        match opened.events.recv().await {
            Some(SocketEvent::Open) => Ok(opened),
            _ => Err(ClientError::Connection(
                "the browser reports no reason".to_string(),
            )),
        }
    }

    pub(super) async fn send(&mut self, frame: Frame) -> Result<(), ClientError> {
        // A socket that is not open drops the message without an error.
        if self.socket.ready_state() != WebSocket::OPEN {
            return Err(ClientError::Closed(self.reason()));
        }
        match &frame {
            Frame::Text(text) => self.socket.send_with_str(text),
            Frame::Binary(bytes) => self.socket.send_with_u8_array(bytes),
        }
        .map_err(|_| ClientError::Closed(self.reason()))
    }

    pub(super) async fn next(&mut self) -> Result<Frame, CloseReason> {
        loop {
            match self.events.recv().await {
                Some(SocketEvent::Frame(frame)) => return Ok(frame),
                Some(SocketEvent::Open) => {}
                None => return Err(self.reason()),
            }
        }
    }

    pub(super) async fn close(self) {}

    fn reason(&self) -> CloseReason {
        self.state.closed.get().unwrap_or(CloseReason::Lost)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        // The callbacks are dropped with this value, so the browser must not call them again.
        self.socket.set_onopen(None);
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        // The browser sends what is buffered first.
        let _ = self.socket.close_with_code(CloseReason::Finished.code());
    }
}

/// The payload of a message event. `None` for a message that is too large.
fn frame(data: &JsValue) -> Option<Frame> {
    if let Some(text) = data.as_string() {
        return (text.len() <= MAX_MESSAGE_SIZE).then_some(Frame::Text(text));
    }
    let buffer = data.dyn_ref::<js_sys::ArrayBuffer>()?;
    if buffer.byte_length() as usize > MAX_MESSAGE_SIZE {
        return None;
    }
    let bytes = js_sys::Uint8Array::new(buffer).to_vec();
    Some(Frame::Binary(bytes.into()))
}
