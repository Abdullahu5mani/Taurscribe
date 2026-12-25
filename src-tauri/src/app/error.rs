//! The error a command returns. The frontend has always received a command's
//! error as a plain string, and `AppError` serialises to exactly that string;
//! what it adds is `?` on database, file and JSON errors without a
//! `.map_err(|e| e.to_string())` at every call.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppError(String);

impl AppError {
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The library errors commands meet, carried by their own message.
macro_rules! from_error {
    ($($ty:ty),* $(,)?) => {$(
        impl From<$ty> for AppError {
            fn from(error: $ty) -> Self {
                AppError(error.to_string())
            }
        }
    )*};
}

from_error!(
    rusqlite::Error,
    std::io::Error,
    serde_json::Error,
    tauri::Error,
    std::num::ParseIntError,
    std::num::ParseFloatError,
    std::string::FromUtf8Error,
    zip::result::ZipError,
    hound::Error,
    anyhow::Error,
    std::time::SystemTimeError,
);

impl<T> From<std::sync::PoisonError<T>> for AppError {
    fn from(error: std::sync::PoisonError<T>) -> Self {
        AppError(error.to_string())
    }
}

impl From<String> for AppError {
    fn from(message: String) -> Self {
        AppError(message)
    }
}

impl From<&str> for AppError {
    fn from(message: &str) -> Self {
        AppError(message.to_owned())
    }
}

impl From<AppError> for String {
    fn from(error: AppError) -> Self {
        error.0
    }
}

// Reads like the string it carries (`.contains(..)`, comparisons in tests).
impl std::ops::Deref for AppError {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for AppError {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for AppError {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<String> for AppError {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other
    }
}

impl serde::Serialize for AppError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_and_io_errors_keep_their_message_and_serialise_as_a_plain_string() {
        fn read() -> AppResult<()> {
            std::fs::read("/definitely/not/here")?;
            Ok(())
        }
        let error = read().unwrap_err();
        let io = std::fs::read("/definitely/not/here").unwrap_err().to_string();
        assert_eq!(error.message(), io);
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            serde_json::to_string(&io).unwrap()
        );

        fn query() -> AppResult<i64> {
            let conn = rusqlite::Connection::open_in_memory()?;
            Ok(conn.query_row("SELECT nope FROM missing", [], |r| r.get(0))?)
        }
        assert!(query().unwrap_err().message().contains("no such table"));
    }

    #[test]
    fn string_errors_pass_through_unchanged() {
        fn helper() -> Result<(), String> {
            Err("Meeting not found".into())
        }
        fn command() -> AppResult<()> {
            helper()?;
            Ok(())
        }
        assert_eq!(String::from(command().unwrap_err()), "Meeting not found");
    }
}
