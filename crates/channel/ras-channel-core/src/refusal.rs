//! A message the server did not pass to the handler.

use ras_auth_core::AccessError;
use serde::{Deserialize, Serialize};

/// A message that the server refused before the handler saw it.
///
/// The connection stays open. A service definition with `receive` needs `From<Refusal>` for the
/// type in `send`, so that the refusal reaches the client as a message of your own protocol:
///
/// ```rust
/// # use ras_channel_core::Refusal;
/// # use serde::{Deserialize, Serialize};
/// #[derive(Serialize, Deserialize)]
/// enum BoardEvent {
///     Moved { card: u64 },
///     Refused(Refusal),
/// }
///
/// impl From<Refusal> for BoardEvent {
///     fn from(refusal: Refusal) -> Self {
///         Self::Refused(refusal)
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Refusal {
    /// The name of the message, as the service definition spells it. `None` when the message
    /// could not be read.
    pub message: Option<String>,
    /// Why it was refused.
    pub reason: RefusalReason,
}

impl Refusal {
    /// A refusal of the message with this name.
    pub fn new(message: Option<&str>, reason: RefusalReason) -> Self {
        Self {
            message: message.map(str::to_string),
            reason,
        }
    }
}

/// Why a message was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RefusalReason {
    /// The message is not one that the channel receives, or does not decode.
    Unreadable,
    /// The caller has no permission to send this message, or may not do this with the resource.
    Forbidden,
    /// The resource is missing, or the caller may not know that it exists.
    NotFound,
    /// The server could not check the access.
    Unavailable,
}

impl From<&AccessError> for RefusalReason {
    fn from(error: &AccessError) -> Self {
        match error {
            AccessError::NotFound => Self::NotFound,
            AccessError::Forbidden => Self::Forbidden,
            _ => Self::Unavailable,
        }
    }
}
