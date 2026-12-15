use akort_proto::v1;
use akort_proto::v1::IssueCode;

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("decode: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("transport: {0}")]
    Transport(#[from] tonic::transport::Error),
    #[error("migration {version} checksum mismatch: recorded {recorded}, shipped {shipped}")]
    MigrationChecksum {
        version: i64,
        recorded: String,
        shipped: String,
    },
    #[error("state directory belongs to environment {found}, not {expected}")]
    IdentityMismatch { expected: String, found: String },
    #[error(
        "refusing plaintext listener on non-loopback {0}; use loopback or set allow_insecure_plaintext_remote"
    )]
    InsecureListener(std::net::SocketAddr),
    #[error("writer thread stopped")]
    WriterStopped,
    #[error("mesh handshake failed: {0}")]
    MeshHandshake(String),
    #[error("presented TLS SPKI is not covered by a pinned rotation record; re-pair required")]
    SpkiPinMismatch,
    #[error("bundle quarantine rejected: {0}")]
    QuarantineRejected(String),
    #[error("containment unavailable: {0}")]
    Containment(String),
    #[error("secret vault unavailable: {0}")]
    VaultUnavailable(String),
    #[error("{0}")]
    Invalid(String),
    #[error("not implemented yet: {0}")]
    Unsupported(String),
}

impl From<DaemonError> for tonic::Status {
    fn from(error: DaemonError) -> Self {
        match error {
            DaemonError::Invalid(message) => tonic::Status::invalid_argument(message),
            DaemonError::Unsupported(message) => tonic::Status::unimplemented(message),
            DaemonError::MeshHandshake(_) | DaemonError::SpkiPinMismatch => {
                tonic::Status::unauthenticated(error.to_string())
            }
            DaemonError::QuarantineRejected(_) | DaemonError::Containment(_) => {
                tonic::Status::failed_precondition(error.to_string())
            }
            DaemonError::VaultUnavailable(_) => tonic::Status::unavailable(error.to_string()),
            other => tonic::Status::internal(other.to_string()),
        }
    }
}

/// A typed rejection: the command was validly addressed but refused. Boxed to keep `Result` small.
#[derive(Debug, Clone, PartialEq)]
pub struct Rejection(Box<v1::Issue>);

impl Rejection {
    pub fn issue(&self) -> &v1::Issue {
        &self.0
    }

    pub fn into_issue(self) -> v1::Issue {
        *self.0
    }

    pub fn code(&self) -> Option<IssueCode> {
        self.0.code.and_then(|raw| IssueCode::try_from(raw).ok())
    }

    pub fn with_winner(mut self, winner: v1::Ref) -> Self {
        self.0.winner = Some(winner);
        self
    }

    pub fn with_blockers(mut self, blockers: v1::Ref) -> Self {
        self.0.blockers = Some(blockers);
        self
    }

    pub fn with_count(mut self, count: u64) -> Self {
        self.0.blocker_count = Some(count);
        self
    }
}

pub fn issue(code: IssueCode) -> Rejection {
    Rejection(Box::new(v1::Issue {
        code: Some(code as i32),
        ..Default::default()
    }))
}

pub fn invalid() -> Rejection {
    issue(IssueCode::InvalidArgument)
}

pub fn not_found() -> Rejection {
    issue(IssueCode::NotFound)
}

pub fn unsupported() -> Rejection {
    issue(IssueCode::Unsupported)
}

pub fn revision_conflict(current: u64) -> Rejection {
    let mut rejection = issue(IssueCode::RevisionConflict);
    rejection.0.current_revision = Some(current);
    rejection
}

pub fn gate_blocked(blockers: v1::Ref, count: u64) -> Rejection {
    issue(IssueCode::GateBlocked)
        .with_blockers(blockers)
        .with_count(count)
}

/// Host-internal rejections surface as `FAILED_PRECONDITION` carrying the issue code name.
pub fn issue_status(rejection: Rejection) -> tonic::Status {
    let code = rejection
        .code()
        .map(|code| code.as_str_name())
        .unwrap_or("ISSUE_CODE_UNKNOWN");
    tonic::Status::failed_precondition(code)
}

pub fn conflict_with(code: IssueCode, winner: v1::Ref) -> Rejection {
    issue(code).with_winner(winner)
}
