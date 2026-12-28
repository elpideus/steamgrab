use std::fmt::Display;

/// A message for the user. Anything printable converts into it with `?`.
#[derive(Debug)]
pub struct Error(pub String);

pub type Res<T = ()> = Result<T, Error>;

// `Error` itself has no `Display`, which is what keeps this from overlapping `From<Error>`.
impl<T: Display> From<T> for Error {
    fn from(e: T) -> Error {
        Error(e.to_string())
    }
}

pub trait Context<T> {
    /// Puts `what` in front of the error message.
    fn context(self, what: impl Display) -> Res<T>;
}

impl<T, E: Into<Error>> Context<T> for Result<T, E> {
    fn context(self, what: impl Display) -> Res<T> {
        self.map_err(|e| Error(format!("{what}: {}", e.into().0)))
    }
}

#[macro_export]
macro_rules! bail {
    ($($t:tt)*) => { return Err($crate::err::Error(format!($($t)*))) };
}
