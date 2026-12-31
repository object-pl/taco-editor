//! What the agent needs to know before it starts: where the model is and how much it may do.
//!
//! The values come from the agent kind in `machine.toml` (`args` and `env`), never from the
//! device that starts the agent:
//!
//! ```toml
//! [agents.kinds.taco]
//! program = "/opt/taco/taco-agent"
//! args = ["--endpoint", "http://192.0.2.10:8000/v1", "--model", "qwen"]
//! [agents.kinds.taco.env]
//! TACO_AGENT_KEY = "..."   # only for an endpoint that wants a key
//!
//! [agents.kinds.taco-claude]
//! program = "/opt/taco/taco-agent"
//! args = ["--provider", "anthropic"]          # endpoint https://api.anthropic.com/v1, model claude-sonnet-5-5
//! [agents.kinds.taco-claude.env]
//! ANTHROPIC_API_KEY = "..."
//! ```

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const USAGE: &str = "taco-agent: Taco's own coding agent. It speaks ACP (version 1) on stdin and stdout.

  --provider NAME         openai (default): any OpenAI-compatible server, POST <endpoint>/chat/completions with tool calling
                          anthropic: the Anthropic Messages API, POST <endpoint>/messages              [TACO_AGENT_PROVIDER]
  --endpoint URL          base URL, for example http://192.0.2.10:8000/v1   (anthropic: https://api.anthropic.com/v1)
                                                                                                         [TACO_AGENT_ENDPOINT]
  --model NAME            model id the server knows                          (anthropic: claude-sonnet-5-5)   [TACO_AGENT_MODEL]
  --key-env NAME          environment variable that holds the API key (openai: TACO_AGENT_KEY, no key is sent when it is
                          unset; anthropic: ANTHROPIC_API_KEY, required)
  --context-tokens N      size of the model's context window in tokens (default 32768)             [TACO_AGENT_CONTEXT_TOKENS]
  --max-output-tokens N   longest answer of one request (anthropic only, default 8192)
  --max-steps N           model requests in one turn before the turn stops (default 40)
  --command-timeout SECS  longest a command the user approved may run (default 120)
  --no-thinking           openai: ask the server not to let the model think first (chat_template_kwargs.enable_thinking=false)
  --no-prompt-cache       anthropic: do not mark the system prompt and tools for prompt caching (on by default)
  --session-dir PATH      folder for saved sessions (default: sessions in $XDG_STATE_HOME/taco-agent,
                          ~/.local/state/taco-agent or %LOCALAPPDATA%\\taco-agent)                     [TACO_AGENT_SESSION_DIR]
  --no-save-sessions      do not save session history on disk
  --version";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    OpenAi,
    Anthropic,
}

impl ProviderKind {
    fn parse(name: &str) -> Result<Self, String> {
        match name {
            "openai" => Ok(Self::OpenAi),
            "anthropic" => Ok(Self::Anthropic),
            other => Err(format!("the provider is openai or anthropic, not {other}")),
        }
    }

    fn default_endpoint(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => None,
            Self::Anthropic => Some("https://api.anthropic.com/v1"),
        }
    }

    fn default_model(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => None,
            Self::Anthropic => Some("claude-sonnet-5-5"),
        }
    }

    fn default_key_env(self) -> &'static str {
        match self {
            Self::OpenAi => "TACO_AGENT_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub provider: ProviderKind,
    /// Without a trailing slash; `/chat/completions` or `/messages` is appended to it.
    pub endpoint: String,
    pub model: String,
    key: Option<String>,
    /// The name of the environment variable the key came from; commands the agent runs do not inherit it.
    pub key_env: String,
    pub context_tokens: usize,
    pub max_output_tokens: usize,
    pub max_steps: usize,
    pub command_timeout: Duration,
    pub thinking: bool,
    /// Anthropic: mark the stable prefix (system prompt and tools) with `cache_control`.
    pub prompt_cache: bool,
    pub session_dir: Option<PathBuf>,
    pub save_sessions: bool,
}

impl fmt::Debug for Config {
    // The key never reaches a log: it prints as present or absent.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("provider", &self.provider)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("key", &if self.key.is_some() { "[REDACTED_SECRET]" } else { "none" })
            .field("context_tokens", &self.context_tokens)
            .field("max_steps", &self.max_steps)
            .field("command_timeout", &self.command_timeout)
            .field("session_dir", &self.session_dir)
            .field("save_sessions", &self.save_sessions)
            .finish()
    }
}

pub enum Parsed {
    Run(Config),
    /// Text for stdout (help or version) and nothing to run.
    Print(String),
}

impl Config {
    pub fn new(endpoint: &str, model: &str) -> Self {
        Config {
            provider: ProviderKind::OpenAi,
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            model: model.to_owned(),
            key: None,
            key_env: "TACO_AGENT_KEY".to_owned(),
            context_tokens: 32768,
            max_output_tokens: 8192,
            max_steps: 40,
            command_timeout: Duration::from_secs(120),
            thinking: true,
            prompt_cache: true,
            session_dir: None,
            save_sessions: true,
        }
    }

    pub fn with_key(mut self, key: Option<String>) -> Self {
        self.key = key.filter(|k| !k.is_empty());
        self
    }

    pub fn with_provider(mut self, provider: ProviderKind) -> Self {
        self.provider = provider;
        self
    }

    pub fn with_session_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.session_dir = dir;
        self
    }

    pub fn with_save_sessions(mut self, save: bool) -> Self {
        self.save_sessions = save;
        self
    }

    pub fn active_session_dir(&self) -> Option<&Path> {
        self.session_dir.as_deref().filter(|_| self.save_sessions)
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// Reads the command line and the environment (`env` answers for a variable name).
    pub fn parse(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> Result<Parsed, String> {
        let mut provider = env("TACO_AGENT_PROVIDER");
        let mut endpoint = env("TACO_AGENT_ENDPOINT");
        let mut model = env("TACO_AGENT_MODEL");
        let mut key_env = None;
        let mut context = env("TACO_AGENT_CONTEXT_TOKENS").and_then(|v| v.parse().ok());
        let mut output = None;
        let mut steps = None;
        let mut timeout = None;
        let mut thinking = true;
        let mut prompt_cache = true;
        let mut session_dir = env("TACO_AGENT_SESSION_DIR").filter(|v| !v.is_empty());
        let mut save_sessions = true;
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let mut value = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
            match arg.as_str() {
                "--help" | "-h" => return Ok(Parsed::Print(USAGE.to_owned())),
                "--version" => return Ok(Parsed::Print(format!("taco-agent {}", taco_agents::build_version()))),
                "--provider" => provider = Some(value("--provider")?),
                "--endpoint" => endpoint = Some(value("--endpoint")?),
                "--model" => model = Some(value("--model")?),
                "--key-env" => key_env = Some(value("--key-env")?),
                "--context-tokens" => context = Some(number(&value("--context-tokens")?, "--context-tokens")?),
                "--max-output-tokens" => output = Some(number(&value("--max-output-tokens")?, "--max-output-tokens")?),
                "--max-steps" => steps = Some(number(&value("--max-steps")?, "--max-steps")?),
                "--command-timeout" => timeout = Some(number(&value("--command-timeout")?, "--command-timeout")?),
                "--no-thinking" => thinking = false,
                "--no-prompt-cache" => prompt_cache = false,
                "--session-dir" => {
                    let dir = value("--session-dir")?;
                    if dir.is_empty() {
                        return Err("--session-dir needs a non-empty path".into());
                    }
                    session_dir = Some(dir);
                }
                "--no-save-sessions" => save_sessions = false,
                other => return Err(format!("unknown argument {other}; see --help")),
            }
        }
        let provider = ProviderKind::parse(provider.as_deref().filter(|p| !p.is_empty()).unwrap_or("openai"))?;
        let endpoint = endpoint
            .filter(|e| !e.is_empty())
            .or_else(|| provider.default_endpoint().map(str::to_owned))
            .ok_or("no model endpoint: pass --endpoint or set TACO_AGENT_ENDPOINT")?;
        if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
            return Err(format!("the endpoint has to start with http:// or https://, not {endpoint}"));
        }
        let model = model
            .filter(|m| !m.is_empty())
            .or_else(|| provider.default_model().map(str::to_owned))
            .ok_or("no model name: pass --model or set TACO_AGENT_MODEL")?;
        let key_env = key_env.unwrap_or_else(|| provider.default_key_env().to_owned());
        let mut config = Config::new(&endpoint, &model).with_key(env(&key_env)).with_provider(provider);
        config.key_env = key_env;
        config.thinking = thinking;
        config.prompt_cache = prompt_cache;
        config.session_dir = session_dir.map(PathBuf::from).or_else(|| default_session_dir(env));
        config.save_sessions = save_sessions;
        if let Some(n) = context {
            if n < 2048 {
                return Err("--context-tokens must be at least 2048".into());
            }
            config.context_tokens = n;
        }
        if let Some(n) = output {
            config.max_output_tokens = n.max(256);
        }
        if let Some(n) = steps {
            config.max_steps = n.max(1);
        }
        if let Some(n) = timeout {
            config.command_timeout = Duration::from_secs(n as u64);
        }
        if provider == ProviderKind::Anthropic && config.key().is_none() {
            return Err(format!(
                "the anthropic provider needs an API key in the environment variable {}",
                config.key_env
            ));
        }
        Ok(Parsed::Run(config))
    }
}

fn default_session_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let var = |name: &str| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let state = if cfg!(windows) {
        var("LOCALAPPDATA")?
    } else {
        var("XDG_STATE_HOME").or_else(|| var("HOME").map(|h| h.join(".local").join("state")))?
    };
    Some(state.join("taco-agent").join("sessions"))
}

fn number(text: &str, name: &str) -> Result<usize, String> {
    text.parse().map_err(|_| format!("{name} needs a whole number, not {text}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn run(list: &[&str], env: &[(&str, &str)]) -> Result<Config, String> {
        let env: Vec<(String, String)> = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        let lookup = move |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        match Config::parse(&args(list), &lookup)? {
            Parsed::Run(c) => Ok(c),
            Parsed::Print(_) => Err("printed".into()),
        }
    }

    #[test]
    fn flags_and_environment_name_the_model() {
        let c = run(&["--endpoint", "http://192.0.2.10:8000/v1/", "--model", "qwen"], &[]).unwrap();
        assert_eq!(c.endpoint, "http://192.0.2.10:8000/v1");
        assert_eq!(c.model, "qwen");
        assert_eq!(c.provider, ProviderKind::OpenAi);
        assert!(c.key().is_none());
        let c = run(&[], &[("TACO_AGENT_ENDPOINT", "http://192.0.2.1/v1"), ("TACO_AGENT_MODEL", "m")]).unwrap();
        assert_eq!(c.model, "m");
    }

    #[test]
    fn the_key_comes_from_the_environment_and_never_prints() {
        let c = run(
            &["--endpoint", "https://example.com/v1", "--model", "m", "--key-env", "MY_KEY"],
            &[("MY_KEY", "fake-secret-value")],
        )
        .unwrap();
        assert_eq!(c.key(), Some("fake-secret-value"));
        assert!(!format!("{c:?}").contains("fake-secret-value"));
        assert_eq!(c.key_env, "MY_KEY");
    }

    #[test]
    fn missing_or_wrong_values_are_refused_with_a_reason() {
        assert!(run(&["--model", "m"], &[]).unwrap_err().contains("endpoint"));
        assert!(run(&["--endpoint", "http://x/v1"], &[]).unwrap_err().contains("model"));
        assert!(run(&["--endpoint", "ftp://x", "--model", "m"], &[]).unwrap_err().contains("http"));
        assert!(run(&["--endpoint", "http://x", "--model", "m", "--max-steps", "many"], &[]).is_err());
        assert!(run(&["--bogus"], &[]).unwrap_err().contains("--bogus"));
        assert!(run(&["--provider", "gemini"], &[]).unwrap_err().contains("openai or anthropic"));
    }

    #[test]
    fn the_anthropic_provider_has_defaults_and_needs_its_key() {
        let c = run(&["--provider", "anthropic"], &[("ANTHROPIC_API_KEY", "fake-key")]).unwrap();
        assert_eq!(c.provider, ProviderKind::Anthropic);
        assert_eq!(c.endpoint, "https://api.anthropic.com/v1");
        assert_eq!(c.model, "claude-sonnet-5-5");
        assert_eq!(c.key(), Some("fake-key"));
        let why = run(&["--provider", "anthropic"], &[]).unwrap_err();
        assert!(why.contains("ANTHROPIC_API_KEY"), "{why}");
        let c =
            run(&["--provider", "anthropic", "--model", "claude-haiku-5-5"], &[("ANTHROPIC_API_KEY", "k")]).unwrap();
        assert_eq!(c.model, "claude-haiku-5-5");
    }

    #[test]
    fn session_folder_comes_from_flag_env_or_state_home_and_can_be_turned_off() {
        fn flat<'a>(extra: &[&'a str]) -> Vec<&'a str> {
            [&["--endpoint", "http://192.0.2.1/v1", "--model", "m"], extra].concat()
        }
        if cfg!(windows) {
            let c = run(&flat(&[]), &[("LOCALAPPDATA", r"C:\Users\me\AppData\Local")]).unwrap();
            assert_eq!(c.active_session_dir(), Some(Path::new(r"C:\Users\me\AppData\Local\taco-agent\sessions")));
        } else {
            let c = run(&flat(&[]), &[("XDG_STATE_HOME", "/state"), ("HOME", "/home/me")]).unwrap();
            assert_eq!(c.active_session_dir(), Some(Path::new("/state/taco-agent/sessions")));
            let c = run(&flat(&[]), &[("HOME", "/home/me")]).unwrap();
            assert_eq!(c.active_session_dir(), Some(Path::new("/home/me/.local/state/taco-agent/sessions")));
        }
        let c = run(&flat(&[]), &[("TACO_AGENT_SESSION_DIR", "/custom/env")]).unwrap();
        assert_eq!(c.active_session_dir(), Some(Path::new("/custom/env")));
        let c = run(&flat(&["--session-dir", "/custom/flag"]), &[("TACO_AGENT_SESSION_DIR", "/custom/env")]).unwrap();
        assert_eq!(c.active_session_dir(), Some(Path::new("/custom/flag")));
        let c = run(&flat(&["--session-dir", "/custom/flag", "--no-save-sessions"]), &[]).unwrap();
        assert!(!c.save_sessions);
        assert_eq!(c.active_session_dir(), None);
        assert!(run(&flat(&["--session-dir", ""]), &[]).is_err());
    }
}
