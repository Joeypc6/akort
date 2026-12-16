use std::fmt;

use crate::wire::PrivacyMode;

pub const DEFAULT_BIND: &str = "0.0.0.0:8080";
pub const DEFAULT_RENDEZVOUS_MAX: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushSinkKind {
    Memory,
    Apns,
    Fcm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub bind: String,
    /// `None` disables every admin route (404).
    pub admin_token: Option<String>,
    pub portal_origins: Vec<String>,
    pub trust_proxy: bool,
    pub push_sink: PushSinkKind,
    pub rendezvous_max: usize,
    pub wake_policy: PrivacyMode,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.to_owned(),
            admin_token: None,
            portal_origins: Vec::new(),
            trust_proxy: false,
            push_sink: PushSinkKind::Memory,
            rendezvous_max: DEFAULT_RENDEZVOUS_MAX,
            wake_policy: PrivacyMode::Typed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub var: &'static str,
    pub value: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {:?}", self.var, self.value)
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |name: &str| {
            lookup(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let invalid = |var: &'static str, value: String| ConfigError { var, value };
        let mut config = Self::default();
        if let Some(bind) = get("COORD_BIND") {
            config.bind = bind;
        }
        config.admin_token = get("COORD_ADMIN_TOKEN");
        if let Some(origins) = get("COORD_PORTAL_ORIGINS") {
            config.portal_origins = origins
                .split(',')
                .map(|o| o.trim().trim_end_matches('/').to_owned())
                .filter(|o| !o.is_empty())
                .collect();
            if let Some(bad) = config
                .portal_origins
                .iter()
                .find(|o| !(o.starts_with("https://") || o.starts_with("http://")))
            {
                return Err(invalid("COORD_PORTAL_ORIGINS", bad.clone()));
            }
        }
        if let Some(v) = get("COORD_TRUST_PROXY") {
            config.trust_proxy = match v.as_str() {
                "1" | "true" => true,
                "0" | "false" => false,
                _ => return Err(invalid("COORD_TRUST_PROXY", v)),
            };
        }
        if let Some(v) = get("COORD_PUSH_SINK") {
            config.push_sink = match v.as_str() {
                "memory" => PushSinkKind::Memory,
                "apns" => PushSinkKind::Apns,
                "fcm" => PushSinkKind::Fcm,
                _ => return Err(invalid("COORD_PUSH_SINK", v)),
            };
        }
        if let Some(v) = get("COORD_RENDEZVOUS_MAX") {
            config.rendezvous_max = v
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("COORD_RENDEZVOUS_MAX", v))?;
        }
        if let Some(v) = get("COORD_WAKE_POLICY") {
            config.wake_policy = match v.as_str() {
                "typed" => PrivacyMode::Typed,
                "generic" => PrivacyMode::Generic,
                _ => return Err(invalid("COORD_WAKE_POLICY", v)),
            };
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn parse(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    /// The README's worst-case memory budget fits the 512Mi limit only at this default.
    #[test]
    fn default_rendezvous_max_fits_the_memory_budget() {
        assert_eq!(DEFAULT_RENDEZVOUS_MAX, 4_000);
        assert_eq!(parse(&[]).expect("defaults").rendezvous_max, 4_000);
    }

    #[test]
    fn defaults_when_unset() {
        assert_eq!(parse(&[]).unwrap(), Config::default());
    }

    #[test]
    fn parses_every_variable() {
        let config = parse(&[
            ("COORD_BIND", "127.0.0.1:9000"),
            ("COORD_ADMIN_TOKEN", "secret"),
            (
                "COORD_PORTAL_ORIGINS",
                "https://a.example, https://b.example/",
            ),
            ("COORD_TRUST_PROXY", "1"),
            ("COORD_PUSH_SINK", "fcm"),
            ("COORD_RENDEZVOUS_MAX", "5"),
            ("COORD_WAKE_POLICY", "generic"),
        ])
        .unwrap();
        assert_eq!(config.bind, "127.0.0.1:9000");
        assert_eq!(config.admin_token.as_deref(), Some("secret"));
        assert_eq!(
            config.portal_origins,
            vec!["https://a.example", "https://b.example"]
        );
        assert!(config.trust_proxy);
        assert_eq!(config.push_sink, PushSinkKind::Fcm);
        assert_eq!(config.rendezvous_max, 5);
        assert_eq!(config.wake_policy, PrivacyMode::Generic);
    }

    #[test]
    fn rejects_bad_values() {
        assert_eq!(
            parse(&[("COORD_PUSH_SINK", "smtp")]).unwrap_err().var,
            "COORD_PUSH_SINK"
        );
        assert!(parse(&[("COORD_RENDEZVOUS_MAX", "0")]).is_err());
        assert!(parse(&[("COORD_WAKE_POLICY", "loud")]).is_err());
        assert!(parse(&[("COORD_PORTAL_ORIGINS", "*")]).is_err());
    }
}
