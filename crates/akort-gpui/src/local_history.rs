use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryRequest {
    Projects,
    Threads {
        project_id: String,
        status: String,
        offset: usize,
    },
    Messages {
        thread_id: String,
        offset: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryResponse {
    Projects(Vec<HistoryProject>),
    Threads {
        rows: Vec<HistoryThread>,
        more: bool,
    },
    Messages {
        rows: Vec<HistoryMessage>,
        more: bool,
    },
}

pub trait HistorySource: Send + Sync {
    fn load(&self, request: HistoryRequest) -> Result<HistoryResponse, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryProject {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryThread {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMessage {
    pub role: String,
    pub text: String,
}

pub type SharedHistorySource = Arc<dyn HistorySource>;
