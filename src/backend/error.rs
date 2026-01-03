use std::fmt;

#[derive(Debug)]
pub enum BackendError {
    NotAvailable(String),
    Platform(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAvailable(m) => write!(f, "not available: {m}"),
            Self::Platform(m) => write!(f, "platform error: {m}"),
        }
    }
}

impl std::error::Error for BackendError {}

#[cfg(windows)]
impl From<windows::core::Error> for BackendError {
    fn from(e: windows::core::Error) -> Self {
        BackendError::Platform(format!("{e}"))
    }
}
