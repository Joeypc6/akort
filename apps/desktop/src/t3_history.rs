use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use akort_gpui::local_history::{
    HistoryMessage, HistoryPanelRow, HistoryProject, HistoryRequest, HistoryResponse,
    HistorySection, HistorySource, HistoryThread, HistoryTreeThread, HistoryWorkspace,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ERROR: &str = "The local T3 history bridge could not complete the request.";
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
const MAX_INPUT: usize = 64 * 1024;

pub struct T3History {
    bridge: PathBuf,
}

impl T3History {
    pub fn new(bridge: PathBuf) -> Self {
        Self { bridge }
    }

    async fn query(&self, request: Value) -> Result<Value, String> {
        let input = serde_json::to_vec(&request).map_err(|_| ERROR.to_owned())?;
        if input.len() > MAX_INPUT {
            return Err(ERROR.to_owned());
        }
        let mut command =
            tokio::process::Command::new(if cfg!(windows) { "node.exe" } else { "node" });
        command.env_clear();
        for name in [
            "PATH",
            "SystemRoot",
            "USERPROFILE",
            "HOME",
            "T3_HISTORY_DIR",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .arg("--disable-warning=ExperimentalWarning")
            .arg(&self.bridge)
            .arg("--stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().map_err(|_| ERROR.to_owned())?;
        let mut stdin = child.stdin.take().ok_or_else(|| ERROR.to_owned())?;
        let stdout = child.stdout.take().ok_or_else(|| ERROR.to_owned())?;
        let operation = async {
            let write = async move { stdin.write_all(&input).await };
            let read = async {
                let mut output = Vec::new();
                stdout.take(MAX_OUTPUT + 1).read_to_end(&mut output).await?;
                Ok::<_, std::io::Error>(output)
            };
            let (written, output, status) = tokio::join!(write, read, child.wait());
            written.map_err(|_| ERROR.to_owned())?;
            let output = output.map_err(|_| ERROR.to_owned())?;
            if !status.map_err(|_| ERROR.to_owned())?.success() || output.len() as u64 > MAX_OUTPUT
            {
                return Err(ERROR.to_owned());
            }
            serde_json::from_slice(&output).map_err(|_| ERROR.to_owned())
        };
        tokio::time::timeout(Duration::from_secs(10), operation)
            .await
            .map_err(|_| ERROR.to_owned())?
    }
}

fn field(row: &Value, key: &str) -> Result<String, String> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ERROR.to_owned())
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value], String> {
    value[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| ERROR.to_owned())
}

fn optional_field(row: &Value, key: &str) -> Option<String> {
    row[key].as_str().map(str::to_owned)
}

fn workspace(value: &Value) -> Result<HistoryResponse, String> {
    Ok(HistoryResponse::Workspace(HistoryWorkspace {
        selected_id: field(value, "selected_id")?,
        more: value["more"].as_bool().ok_or_else(|| ERROR.to_owned())?,
        threads: array(value, "threads")?
            .iter()
            .map(|row| {
                Ok(HistoryTreeThread {
                    id: field(row, "id")?,
                    title: field(row, "title")?,
                    status: field(row, "status")?,
                    parent_id: optional_field(row, "parent_id"),
                })
            })
            .collect::<Result<_, String>>()?,
        sections: array(value, "sections")?
            .iter()
            .map(|section| {
                Ok(HistorySection {
                    kind: field(section, "kind")?,
                    title: field(section, "title")?,
                    rows: array(section, "rows")?
                        .iter()
                        .map(|row| {
                            Ok(HistoryPanelRow {
                                title: field(row, "title")?,
                                detail: field(row, "detail")?,
                                thread_id: optional_field(row, "thread_id"),
                            })
                        })
                        .collect::<Result<_, String>>()?,
                })
            })
            .collect::<Result<_, String>>()?,
    }))
}

impl HistorySource for T3History {
    fn load(&self, request: HistoryRequest) -> Result<HistoryResponse, String> {
        let (query, kind, page) = match request {
            HistoryRequest::Projects => (json!({"op":"projects"}), 0, 0),
            HistoryRequest::Threads {
                project_id,
                status,
                offset,
            } => (
                json!({"op":"list", "project":project_id, "status":status, "offset":offset}),
                1,
                200,
            ),
            HistoryRequest::Messages { thread_id, offset } => (
                json!({"op":"messages", "id":thread_id, "offset":offset}),
                2,
                20,
            ),
            HistoryRequest::Workspace { thread_id, offset } => (
                json!({"op":"workspace", "id":thread_id, "offset":offset}),
                3,
                0,
            ),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| ERROR.to_owned())?;
        let value = rt.block_on(self.query(query))?;
        if kind == 3 {
            return workspace(&value);
        }
        let rows = value.as_array().ok_or_else(|| ERROR.to_owned())?;
        match kind {
            0 => Ok(HistoryResponse::Projects(
                rows.iter()
                    .map(|r| {
                        Ok(HistoryProject {
                            id: field(r, "id")?,
                            title: field(r, "title")?,
                        })
                    })
                    .collect::<Result<_, String>>()?,
            )),
            1 => Ok(HistoryResponse::Threads {
                rows: rows
                    .iter()
                    .take(page)
                    .map(|r| {
                        Ok(HistoryThread {
                            id: field(r, "id")?,
                            title: field(r, "title")?,
                        })
                    })
                    .collect::<Result<_, String>>()?,
                more: rows.len() > page,
            }),
            _ => Ok(HistoryResponse::Messages {
                rows: rows
                    .iter()
                    .take(page)
                    .map(|r| {
                        Ok(HistoryMessage {
                            role: field(r, "role")?,
                            text: r
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        })
                    })
                    .collect::<Result<_, String>>()?,
                more: rows.len() > page,
            }),
        }
    }
}
