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
    Workspace {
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
    Workspace(HistoryWorkspace),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryWorkspace {
    pub selected_id: String,
    pub threads: Vec<HistoryTreeThread>,
    pub sections: Vec<HistorySection>,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryTreeThread {
    pub id: String,
    pub title: String,
    pub status: String,
    pub parent_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistorySection {
    pub kind: String,
    pub title: String,
    pub rows: Vec<HistoryPanelRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPanelRow {
    pub title: String,
    pub detail: String,
    pub thread_id: Option<String>,
}

pub type SharedHistorySource = Arc<dyn HistorySource>;
