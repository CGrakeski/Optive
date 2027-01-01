use thiserror::Error;

/// 语言异常种类。宿主错误必须携带此类型，禁止靠解析文案猜测。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExceptionKind {
    BaseException,
    Exception,
    StopIteration,
    #[cfg(feature = "python")]
    PythonError,
    ArithmeticError,
    LookupError,
    Runtime,
    ValueError,
    TypeError,
    /// 二元/一元运算不支持；对外类型名为 `TypeError`，但可与其它 `TypeError` 区分。
    UnsupportedOp,
    SyntaxError,
    AttributeError,
    ZeroDivision,
    KeyError,
    IndexError,
    NameError,
    IOError,
    /// 超时（`with_timeout` 作用域、`Channel.*_timeout` 等）。
    TimeoutError,
    AssertionError,
    NotImplemented,
    RecursionError,
    /// 协作/并行调度下无可运行任务仍阻塞（channel / mutex / await 等）。
    DeadlockError,
    /// 任务被协作式取消（`Task.cancel` / `race` 失败者 / `taskgroup` 退出）。
    Cancelled,
}

impl ExceptionKind {
    pub const ALL: &'static [Self] = &[
        Self::BaseException,
        Self::Exception,
        Self::StopIteration,
        #[cfg(feature = "python")]
        Self::PythonError,
        Self::ArithmeticError,
        Self::LookupError,
        Self::Runtime,
        Self::ValueError,
        Self::TypeError,
        Self::SyntaxError,
        Self::AttributeError,
        Self::ZeroDivision,
        Self::KeyError,
        Self::IndexError,
        Self::NameError,
        Self::IOError,
        Self::TimeoutError,
        Self::AssertionError,
        Self::NotImplemented,
        Self::RecursionError,
        Self::DeadlockError,
        Self::Cancelled,
    ];

    #[must_use]
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::BaseException => "BaseException",
            Self::Exception => "Exception",
            Self::StopIteration => "StopIteration",
            #[cfg(feature = "python")]
            Self::PythonError => "PythonError",
            Self::ArithmeticError => "ArithmeticError",
            Self::LookupError => "LookupError",
            Self::Runtime => "RuntimeError",
            Self::ValueError => "ValueError",
            Self::TypeError | Self::UnsupportedOp => "TypeError",
            Self::SyntaxError => "SyntaxError",
            Self::AttributeError => "AttributeError",
            Self::ZeroDivision => "ZeroDivisionError",
            Self::KeyError => "KeyError",
            Self::IndexError => "IndexError",
            Self::NameError => "NameError",
            Self::IOError => "IOError",
            Self::TimeoutError => "TimeoutError",
            Self::AssertionError => "AssertionError",
            Self::NotImplemented => "NotImplementedError",
            Self::RecursionError => "RecursionError",
            Self::DeadlockError => "DeadlockError",
            Self::Cancelled => "Cancelled",
        }
    }

    #[must_use]
    pub const fn parent(self) -> Option<Self> {
        match self {
            Self::BaseException => None,
            Self::Exception => Some(Self::BaseException),
            // 协作式取消与 Python 的 CancelledError 一样不继承 Exception，
            // 避免被宽泛的业务 `catch (e: Exception)` 静默吞掉。
            Self::Cancelled => Some(Self::BaseException),
            #[cfg(feature = "python")]
            Self::PythonError => Some(Self::Exception),
            Self::StopIteration
            | Self::ArithmeticError
            | Self::LookupError
            | Self::Runtime
            | Self::ValueError
            | Self::TypeError
            | Self::SyntaxError
            | Self::AttributeError
            | Self::NameError
            | Self::IOError
            | Self::TimeoutError
            | Self::AssertionError
            | Self::NotImplemented => Some(Self::Exception),
            Self::UnsupportedOp => Some(Self::TypeError),
            Self::ZeroDivision => Some(Self::ArithmeticError),
            Self::KeyError | Self::IndexError => Some(Self::LookupError),
            Self::RecursionError | Self::DeadlockError => Some(Self::Runtime),
        }
    }

    #[must_use]
    pub fn from_type_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.type_name() == name)
    }
}

#[derive(Debug, Error, Clone)]
pub enum LexError {
    #[error("lex error at {line}:{column}: {message}")]
    Message {
        line: usize,
        column: usize,
        message: String,
    },
}

#[derive(Debug, Error, Clone)]
pub enum ParseError {
    #[error("parse error at {line}:{column}: {message}")]
    Message {
        line: usize,
        column: usize,
        message: String,
    },
}

#[cfg(feature = "python")]
#[derive(Debug)]
pub struct ForeignFailure {
    pub kind: ExceptionKind,
    pub message: String,
    pub value: crate::value::Value,
}
#[cfg(feature = "python")]
impl std::fmt::Display for ForeignFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Error, Clone)]
pub enum RuntimeError {
    #[cfg(feature = "python")]
    #[error("{0}")]
    Foreign(std::sync::Arc<ForeignFailure>),
    #[error("{message}")]
    Host {
        kind: ExceptionKind,
        message: String,
    },
    #[error("{message} at line {line}")]
    AtLine {
        kind: ExceptionKind,
        message: String,
        line: usize,
    },
}

pub type Result<T> = std::result::Result<T, RuntimeError>;

impl ParseError {
    pub fn here(line: usize, column: usize, message: impl Into<String>) -> Self {
        Self::Message {
            line,
            column,
            message: message.into(),
        }
    }
}

impl RuntimeError {
    /// 默认宿主运行时错误（种类为 `RuntimeError`）。
    pub fn msg(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::Runtime, message)
    }

    /// `message` 是异常**正文**，不要带 `TypeError:` 这类类型名前缀。
    /// 人读末行由 [`Self::uncaught_line`] / traceback 用 `kind` 拼一次。
    pub fn typed(kind: ExceptionKind, message: impl Into<String>) -> Self {
        Self::Host {
            kind,
            message: message.into(),
        }
    }

    pub fn type_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::TypeError, message)
    }

    pub fn value_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::ValueError, message)
    }

    pub fn index_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::IndexError, message)
    }

    pub fn key_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::KeyError, message)
    }

    pub fn name_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::NameError, message)
    }

    pub fn attr_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::AttributeError, message)
    }

    pub fn zero_div(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::ZeroDivision, message)
    }

    pub fn recursion_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::RecursionError, message)
    }

    /// 按当前定制包渲染的除零错误（人读文案；类型名仍为 `ZeroDivisionError`）。
    #[must_use]
    pub fn zero_div_diag() -> Self {
        Self::zero_div(crate::custom::render(&crate::custom::Diag::Runtime(
            crate::custom::ErrorKindMsg::ZeroDivision,
        )))
    }

    pub fn io_err(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::IOError, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::UnsupportedOp, message)
    }

    pub fn stop_iteration(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::StopIteration, message)
    }

    pub fn deadlock(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::DeadlockError, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::Cancelled, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::typed(ExceptionKind::TimeoutError, message)
    }

    #[must_use]
    pub fn kind(&self) -> ExceptionKind {
        match self {
            Self::Host { kind, .. } | Self::AtLine { kind, .. } => *kind,
            #[cfg(feature = "python")]
            Self::Foreign(error) => error.kind,
        }
    }

    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Host { message, .. } | Self::AtLine { message, .. } => message.as_str(),
            #[cfg(feature = "python")]
            Self::Foreign(error) => &error.message,
        }
    }

    #[cfg(feature = "python")]
    pub fn foreign(
        kind: ExceptionKind,
        message: impl Into<String>,
        value: crate::value::Value,
    ) -> Self {
        Self::Foreign(std::sync::Arc::new(ForeignFailure {
            kind,
            message: message.into(),
            value,
        }))
    }
    #[cfg(feature = "python")]
    pub fn foreign_value(&self) -> Option<&crate::value::Value> {
        if let Self::Foreign(error) = self {
            Some(&error.value)
        } else {
            None
        }
    }
    pub fn with_message(&self, message: String) -> Self {
        #[cfg(feature = "python")]
        if let Self::Foreign(error) = self {
            return Self::foreign(error.kind, message, error.value.clone());
        }
        Self::typed(self.kind(), message)
    }

    /// 未捕获时的人读末行：`TypeName: 正文`。`message` 本身不含类型名。
    #[must_use]
    pub fn uncaught_line(&self) -> String {
        crate::custom::active_pack().format_exception_line(self.kind().type_name(), self.message())
    }

    #[must_use]
    pub fn with_line(self, line: usize) -> Self {
        #[cfg(feature = "python")]
        if matches!(&self, Self::Foreign(_)) {
            return self;
        }
        Self::AtLine {
            kind: self.kind(),
            message: self.message().to_string(),
            line,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_message_is_body_uncaught_line_adds_kind() {
        let err = RuntimeError::type_err("invalid num literal");
        assert_eq!(err.message(), "invalid num literal");
        assert_eq!(err.uncaught_line(), "TypeError: invalid num literal");
        let rec = RuntimeError::recursion_err("maximum recursion depth exceeded");
        assert_eq!(rec.kind(), ExceptionKind::RecursionError);
        assert_eq!(rec.message(), "maximum recursion depth exceeded");
        assert_eq!(
            rec.uncaught_line(),
            "RecursionError: maximum recursion depth exceeded"
        );
    }
}
