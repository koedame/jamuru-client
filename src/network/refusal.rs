use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    RoomNotFound,
    InvalidPassword,
    RoomFull,
    ServerBusy,
    RateLimited,
    UpdateRequired,
    InvalidMessage,
    Replaced,
    Unknown,
}

impl RefusalCode {
    pub fn from_wire(code: Option<&str>) -> Self {
        match code {
            Some("room_not_found") => Self::RoomNotFound,
            Some("invalid_password") => Self::InvalidPassword,
            Some("room_full") => Self::RoomFull,
            Some("server_busy") => Self::ServerBusy,
            Some("rate_limited") => Self::RateLimited,
            Some("update_required") => Self::UpdateRequired,
            Some("invalid_message") => Self::InvalidMessage,
            _ => Self::Unknown,
        }
    }

    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::RoomNotFound | Self::UpdateRequired | Self::InvalidMessage | Self::Replaced
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: RefusalCode,
    pub message: String,
}

impl Refusal {
    pub fn from_wire(code: Option<&str>, message: String) -> Self {
        Self {
            code: RefusalCode::from_wire(code),
            message,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryFailure {
    pub code: Option<RefusalCode>,
    pub message: String,
}

impl From<String> for EntryFailure {
    fn from(message: String) -> Self {
        Self {
            code: None,
            message,
        }
    }
}

impl From<Refusal> for EntryFailure {
    fn from(refusal: Refusal) -> Self {
        Self {
            code: Some(refusal.code),
            message: refusal.message,
        }
    }
}

impl std::fmt::Display for EntryFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_code_on_the_wire_is_read() {
        for (wire, code) in [
            ("room_not_found", RefusalCode::RoomNotFound),
            ("invalid_password", RefusalCode::InvalidPassword),
            ("room_full", RefusalCode::RoomFull),
            ("server_busy", RefusalCode::ServerBusy),
            ("rate_limited", RefusalCode::RateLimited),
            ("update_required", RefusalCode::UpdateRequired),
            ("invalid_message", RefusalCode::InvalidMessage),
        ] {
            assert_eq!(RefusalCode::from_wire(Some(wire)), code);
        }
    }

    #[test]
    fn a_missing_code_or_one_nobody_knows_is_unknown_whatever_the_words_say() {
        for wire in [Some("something_new"), None] {
            assert_eq!(
                Refusal::from_wire(wire, "Room not found".to_string()).code,
                RefusalCode::Unknown
            );
        }
    }

    #[test]
    fn only_what_asking_again_cannot_change_is_final() {
        assert!(RefusalCode::RoomNotFound.is_final());
        assert!(RefusalCode::UpdateRequired.is_final());
        assert!(RefusalCode::InvalidMessage.is_final());
        assert!(!RefusalCode::InvalidPassword.is_final());
        assert!(!RefusalCode::RoomFull.is_final());
        assert!(!RefusalCode::ServerBusy.is_final());
        assert!(!RefusalCode::RateLimited.is_final());
        assert!(!RefusalCode::Unknown.is_final());
    }
}
