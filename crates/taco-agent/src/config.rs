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
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let mut value = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
            match arg.as_str() {
                "--help" | "-h" => return Ok(Parsed::Print(USAGE.to_owned())),
                "--version" => return Ok(Parsed::Print(format!("taco-agent {}", env!("CARGO_PKG_VERSION")))),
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
}
