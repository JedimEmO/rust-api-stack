//! The socket of a native client, over tokio-tungstenite.

use super::{ClientError, MAX_MESSAGE_SIZE};
use crate::{CloseReason, Frame, SUBPROTOCOL};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{
        Error, Message,
        client::IntoClientRequest,
        http::{
            HeaderValue,
            header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL},
        },
        protocol::WebSocketConfig,
    },
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a closing client waits for the server to answer.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Socket(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Socket {
    pub(super) async fn open(url: &str, token: Option<&str>) -> Result<Self, ClientError> {
        let mut request = url
            .into_client_request()
            .map_err(|error| ClientError::InvalidUrl(error.to_string()))?;
        let headers = request.headers_mut();
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static(SUBPROTOCOL),
        );
        if let Some(token) = token {
            let mut value = HeaderValue::try_from(format!("Bearer {token}"))
                .map_err(|_| ClientError::InvalidToken)?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_MESSAGE_SIZE));
        let connecting = connect_async_with_config(request, Some(config), false);
        match timeout(CONNECT_TIMEOUT, connecting).await {
            Ok(Ok((socket, _))) => Ok(Self(socket)),
            Ok(Err(Error::Http(response))) => Err(ClientError::Refused {
                status: response.status().as_u16(),
                message: error_message(response.body().as_deref().unwrap_or_default()),
            }),
            Ok(Err(error)) => Err(ClientError::Connection(error.to_string())),
            Err(_) => Err(ClientError::Connection("timed out".to_string())),
        }
    }

    pub(super) async fn send(&mut self, frame: Frame) -> Result<(), ClientError> {
        let message = match frame {
            Frame::Text(text) => Message::Text(text.into()),
            Frame::Binary(bytes) => Message::Binary(bytes),
        };
        // The reason of the server is still to be read, and `recv` gives it.
        self.0
            .send(message)
            .await
            .map_err(|_| ClientError::Closed(CloseReason::Lost))
    }

    pub(super) async fn next(&mut self) -> Result<Frame, CloseReason> {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Text(text))) => {
                    return Ok(Frame::Text(text.as_str().to_owned()));
                }
                Some(Ok(Message::Binary(bytes))) => return Ok(Frame::Binary(bytes)),
                Some(Ok(Message::Close(frame))) => {
                    return Err(frame.map_or(CloseReason::Finished, |frame| {
                        CloseReason::from_code(frame.code.into())
                    }));
                }
                // Reading a ping queues the answer, and the next read sends it.
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                Some(Err(Error::Capacity(_))) => return Err(CloseReason::Unreadable),
                Some(Err(_)) | None => return Err(CloseReason::Lost),
            }
        }
    }

    pub(super) async fn close(mut self) {
        let _ = timeout(CLOSE_TIMEOUT, async {
            self.0.close(None).await?;
            while let Some(Ok(_)) = self.0.next().await {}
            Ok::<_, Error>(())
        })
        .await;
    }
}

/// The message of a `{"error": "..."}` response.
fn error_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|body| Some(body.get("error")?.as_str()?.to_string()))
        .unwrap_or_default()
}
