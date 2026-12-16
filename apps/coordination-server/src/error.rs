use std::fmt;

use actix_web::http::{StatusCode, header};
use actix_web::{HttpResponse, ResponseError};

use crate::wire::ErrorBody;

/// Every non-2xx response is `{"error": code}`; tunnel `error` frames reuse [`ApiError::code`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// 400 with a specific validation code such as `invalid_handle` or `invalid_ttl`.
    Validation(&'static str),
    UnknownField,
    BadSignature,
    StaleTimestamp,
    SourceMismatch,
    Unauthorized,
    /// 403 with a specific code such as `signer_not_enrolled`.
    Forbidden(&'static str),
    NotFound,
    /// 409: `handle_exists`, `sender_mismatch`, `replay`.
    Conflict(&'static str),
    PayloadTooLarge,
    RateLimited {
        retry_after_secs: u64,
    },
    NotImplemented,
    Capacity,
}

impl ApiError {
    /// Maps a serde failure (JSON body, WS frame, query string) to `unknown_field` or `fallback`.
    pub fn from_deserialize(err: &impl fmt::Display, fallback: &'static str) -> Self {
        if err.to_string().starts_with("unknown field") {
            Self::UnknownField
        } else {
            Self::Validation(fallback)
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Validation(code) | Self::Conflict(code) | Self::Forbidden(code) => code,
            Self::UnknownField => "unknown_field",
            Self::BadSignature => "bad_signature",
            Self::StaleTimestamp => "stale_timestamp",
            Self::SourceMismatch => "source_mismatch",
            Self::Unauthorized => "unauthorized",
            Self::NotFound => "not_found",
            Self::PayloadTooLarge => "payload_too_large",
            Self::RateLimited { .. } => "rate_limited",
            Self::NotImplemented => "not_implemented",
            Self::Capacity => "capacity",
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for ApiError {}

impl ResponseError for ApiError {
    fn status_code(&self) -> StatusCode {
        match self {
            Self::Validation(_)
            | Self::UnknownField
            | Self::BadSignature
            | Self::StaleTimestamp
            | Self::SourceMismatch => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::NotImplemented => StatusCode::NOT_IMPLEMENTED,
            Self::Capacity => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    fn error_response(&self) -> HttpResponse {
        let mut builder = HttpResponse::build(self.status_code());
        if let Self::RateLimited { retry_after_secs } = self {
            builder.insert_header((header::RETRY_AFTER, retry_after_secs.max(&1).to_string()));
        }
        builder.json(ErrorBody {
            error: self.code().to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::body::to_bytes;

    #[actix_web::test]
    async fn rate_limited_sets_retry_after_and_error_body() {
        let resp = ApiError::RateLimited {
            retry_after_secs: 8,
        }
        .error_response();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(resp.headers().get(header::RETRY_AFTER).unwrap(), "8");
        let body = to_bytes(resp.into_body()).await.unwrap();
        assert_eq!(&body[..], br#"{"error":"rate_limited"}"#);
    }

    #[test]
    fn statuses_match_contract() {
        assert_eq!(
            ApiError::Conflict("replay").status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            ApiError::Capacity.status_code(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            ApiError::NotImplemented.status_code(),
            StatusCode::NOT_IMPLEMENTED
        );
        assert_eq!(ApiError::Validation("invalid_ttl").code(), "invalid_ttl");
    }
}
