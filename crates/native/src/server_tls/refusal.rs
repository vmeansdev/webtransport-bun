//! Typed TLS configuration and rotation refusal errors.

/// A refused TLS configuration together with the stable `E_*` code it maps to:
/// `E_TLS` when the certificate/key material is unusable, `E_INVALID_ARGUMENT`
/// when the request itself is malformed, `E_LIMIT_EXCEEDED` when the SNI map
/// would pass its entry cap, `E_UNSUPPORTED_ARGUMENT` when the option is not
/// available on this build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TlsRefusal {
    pub(crate) code: &'static str,
    pub(crate) detail: String,
}

/// Most SNI entries a server's certificate map may hold, so a caller cannot
/// grow parsed key material without bound.
pub(crate) const MAX_SNI_ENTRIES: usize = 1024;

impl TlsRefusal {
    pub(crate) fn material(detail: impl Into<String>) -> Self {
        Self {
            code: "E_TLS",
            detail: detail.into(),
        }
    }

    pub(crate) fn invalid_argument(detail: impl Into<String>) -> Self {
        Self {
            code: "E_INVALID_ARGUMENT",
            detail: detail.into(),
        }
    }

    pub(crate) fn limit_exceeded(detail: impl Into<String>) -> Self {
        Self {
            code: "E_LIMIT_EXCEEDED",
            detail: detail.into(),
        }
    }

    pub(crate) fn internal(detail: impl Into<String>) -> Self {
        Self {
            code: "E_INTERNAL",
            detail: detail.into(),
        }
    }

    pub(crate) fn unsupported_argument(detail: impl Into<String>) -> Self {
        Self {
            code: "E_UNSUPPORTED_ARGUMENT",
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for TlsRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}
