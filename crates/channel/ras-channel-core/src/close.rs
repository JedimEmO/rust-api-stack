//! Why a channel ended, on both sides of the connection.

use ras_auth_core::AccessError;
use std::fmt;

/// Why a channel ended. The server sends it as the close code of the WebSocket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CloseReason {
    /// The conversation is over: the handler returned, or the client closed. `1000`.
    Finished,
    /// The server stops, for instance because a new version is deployed. Open the channel again,
    /// and another instance answers. `1001`.
    GoingAway,
    /// The other side sent something that is not a valid WebSocket message, or a message over the
    /// size limit. `1002`.
    Unreadable,
    /// The channel accepts no messages, and the client sent one. `1003`.
    NothingAccepted,
    /// The handler or the server failed. `1011`.
    Failed,
    /// The server could not check the session or the access, for instance because the session
    /// store is down. The session may be good; try again later. `1013`.
    Unavailable,
    /// The session ended, or belongs to another user or tenant by now. Sign in again. `4401`.
    SessionEnded,
    /// The caller may not use this channel, or not any more. `4403`.
    Denied,
    /// The client was silent for too long. `4408`.
    Idle,
    /// Another close code.
    Other(u16),
    /// The connection broke without a close code.
    Lost,
}

impl CloseReason {
    /// The WebSocket close code. `1006` stands for a lost connection, and is never sent.
    pub fn code(self) -> u16 {
        match self {
            Self::Finished => 1000,
            Self::GoingAway => 1001,
            Self::Unreadable => 1002,
            Self::NothingAccepted => 1003,
            Self::Failed => 1011,
            Self::Unavailable => 1013,
            Self::SessionEnded => 4401,
            Self::Denied => 4403,
            Self::Idle => 4408,
            Self::Other(code) => code,
            Self::Lost => 1006,
        }
    }

    /// The reason a close code stands for.
    pub fn from_code(code: u16) -> Self {
        match code {
            // 1005 is what a WebSocket reports for a close frame without a code.
            1000 | 1005 => Self::Finished,
            1001 => Self::GoingAway,
            1002 => Self::Unreadable,
            1003 => Self::NothingAccepted,
            1006 => Self::Lost,
            1011 => Self::Failed,
            1013 => Self::Unavailable,
            4401 => Self::SessionEnded,
            4403 => Self::Denied,
            4408 => Self::Idle,
            code => Self::Other(code),
        }
    }
}

/// Why an open channel closes when its access check fails.
impl From<&AccessError> for CloseReason {
    fn from(error: &AccessError) -> Self {
        match error {
            AccessError::NotFound | AccessError::Forbidden => Self::Denied,
            // `Internal`: nobody knows whether the caller still has access.
            _ => Self::Unavailable,
        }
    }
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Finished => "finished",
            Self::GoingAway => "server stops",
            Self::Unreadable => "unreadable message",
            Self::NothingAccepted => "no messages accepted",
            Self::Failed => "internal error",
            Self::Unavailable => "try again later",
            Self::SessionEnded => "session ended",
            Self::Denied => "access denied",
            Self::Idle => "idle",
            Self::Other(code) => return write!(f, "close code {code}"),
            Self::Lost => "connection lost",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_survives_the_wire() {
        for reason in [
            CloseReason::Finished,
            CloseReason::GoingAway,
            CloseReason::Unreadable,
            CloseReason::NothingAccepted,
            CloseReason::Failed,
            CloseReason::Unavailable,
            CloseReason::SessionEnded,
            CloseReason::Denied,
            CloseReason::Idle,
            CloseReason::Other(4000),
            CloseReason::Lost,
        ] {
            assert_eq!(CloseReason::from_code(reason.code()), reason);
        }
    }
}
