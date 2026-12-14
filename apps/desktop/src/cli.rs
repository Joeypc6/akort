use std::path::PathBuf;

use akort_client::BackendMode;
use akort_gpui::session::VIEW_STEMS;

pub const USAGE: &str = "usage: akort-desktop [--backend shadow|grpc://host:port] [--dev] [--size WxH] [--view <stem>] [--screenshot <path.png>]";

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub backend: BackendMode,
    pub dev: bool,
    pub size: (u32, u32),
    pub view: Option<String>,
    pub screenshot: Option<PathBuf>,
}

/// Rejects malformed endpoints, unknown names and incompatible capture inputs.
pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        backend: BackendMode::Shadow,
        dev: false,
        size: (1440, 900),
        view: None,
        screenshot: None,
    };
    while let Some(flag) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--backend" => {
                parsed.backend =
                    BackendMode::parse(&value("--backend")?).map_err(|e| e.to_string())?;
            }
            "--dev" => parsed.dev = true,
            "--size" => parsed.size = parse_size(&value("--size")?)?,
            "--view" => {
                let view = value("--view")?;
                if !VIEW_STEMS.contains(&view.as_str()) {
                    return Err(format!("unknown view `{view}`"));
                }
                parsed.view = Some(view);
            }
            "--screenshot" => {
                let path = PathBuf::from(value("--screenshot")?);
                if path.extension().and_then(|e| e.to_str()) != Some("png") {
                    return Err("--screenshot must name a .png file".to_owned());
                }
                parsed.screenshot = Some(path);
            }
            "-h" | "--help" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    Ok(parsed)
}

fn parse_size(value: &str) -> Result<(u32, u32), String> {
    let (w, h) = value
        .split_once('x')
        .ok_or_else(|| format!("--size must be WxH, got `{value}`"))?;
    let parse = |s: &str| {
        s.parse::<u32>()
            .ok()
            .filter(|n| (320..=8192).contains(n))
            .ok_or_else(|| format!("--size dimensions must be 320..=8192, got `{value}`"))
    };
    Ok((parse(w)?, parse(h)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse(list.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn defaults_are_shadow_prod_1440x900() {
        let a = args(&[]).unwrap();
        assert_eq!(a.backend, BackendMode::Shadow);
        assert!(!a.dev);
        assert_eq!(a.size, (1440, 900));
    }

    #[test]
    fn capture_flags_parse() {
        let a = args(&[
            "--backend",
            "grpc://127.0.0.1:50051",
            "--dev",
            "--size",
            "2560x1440",
            "--view",
            "w2-4k",
            "--screenshot",
            "/tmp/x.png",
        ])
        .unwrap();
        assert!(matches!(a.backend, BackendMode::Grpc { .. }));
        assert!(a.dev);
        assert_eq!(a.size, (2560, 1440));
        assert_eq!(a.view.as_deref(), Some("w2-4k"));
    }

    #[test]
    fn accepts_inline_agent_chat_and_all_view_stems() {
        let inline = args(&["--view", "131-inline-agent-chat"]).unwrap();
        assert_eq!(inline.view.as_deref(), Some("131-inline-agent-chat"));
        assert_eq!(VIEW_STEMS.len(), 35);
        for w2 in [
            "w2-tree",
            "w2-new-thread-popover",
            "w2-context-handoff",
            "w2-account-popover",
            "w2-environments-3mode",
            "w2-portrait",
            "w2-4k",
        ] {
            assert!(VIEW_STEMS.contains(&w2), "missing Wave 2 stem `{w2}`");
        }
        for stem in VIEW_STEMS {
            let parsed = args(&["--view", stem]).unwrap();
            assert_eq!(parsed.view.as_deref(), Some(stem));
        }
    }

    #[test]
    fn rejects_bad_input() {
        assert!(args(&["--backend", "http://x"]).is_err());
        assert!(args(&["--mode", "guided"]).is_err());
        assert!(args(&["--mode", "dense"]).is_err());
        assert!(args(&["--size", "1440"]).is_err());
        assert!(args(&["--view", "999-nope"]).is_err());
        assert!(args(&["--screenshot", "/tmp/x.jpg"]).is_err());
        assert!(args(&["--wat"]).is_err());
    }
}
