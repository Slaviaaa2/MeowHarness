//! `meh search` CLI: web search and API key management for the built-in `web_search` tool.
use anyhow::Result;
use meh_config::{
    credentials::{CredentialStore, KeyringCredentialStore},
    web_search_credential_key, AppConfig,
};
use meh_orchestrator::web_search::{search_with_store, WebSearchRequest};

pub fn tui_request(command: meh_tui::commands::SearchCommand) -> WebSearchRequest {
    WebSearchRequest {
        query: command.query,
        max_results: command.max_results,
        provider: command.provider,
        language: command.language,
        time_range: command.time_range,
        engines: Vec::new(),
        include_domains: Vec::new(),
        exclude_domains: Vec::new(),
        include_raw_content: command.include_raw_content.then_some(true),
    }
}

/// Backend ids accepted by `--provider`.
const PROVIDER_CHOICES: [&str; 7] = [
    "auto",
    "rustxng",
    "tavily",
    "brave",
    "exa",
    "searxng",
    "duckduckgo",
];

/// Backends whose API key/token can be stored with `meh search auth`.
const AUTH_PROVIDERS: [&str; 4] = ["tavily", "brave", "exa", "rustxng"];

/// `meh search [OPTIONS] <QUERY>...`
#[derive(Debug, Clone, clap::Args)]
pub struct SearchArgs {
    /// Backend to use; `auto` walks `web_search.fallback_order` (default: config `web_search.provider`)
    #[arg(long, value_parser = PROVIDER_CHOICES)]
    pub provider: Option<String>,
    /// Number of results (1..=20; default: config `web_search.default_max_results`)
    #[arg(short = 'n', long, value_parser = clap::value_parser!(u8).range(1..=20))]
    pub max_results: Option<u8>,
    /// Language code such as `en` or `ja`
    #[arg(long)]
    pub language: Option<String>,
    /// Restrict results by recency
    #[arg(long, value_parser = ["day", "week", "month", "year"])]
    pub time_range: Option<String>,
    /// RustXNG/SearXNG engine name (repeatable)
    #[arg(long = "engine", value_name = "ENGINE")]
    pub engines: Vec<String>,
    /// Only keep results from this domain (repeatable)
    #[arg(long = "include-domain", value_name = "DOMAIN")]
    pub include_domains: Vec<String>,
    /// Drop results from this domain (repeatable)
    #[arg(long = "exclude-domain", value_name = "DOMAIN")]
    pub exclude_domains: Vec<String>,
    /// Include page contents when the backend supports it
    #[arg(long)]
    pub raw: bool,
    /// Print the normalized response as JSON
    #[arg(long)]
    pub json: bool,
    /// Search query words
    #[arg(required = true, value_name = "QUERY")]
    pub query: Vec<String>,
}

/// `meh search <subcommand>`
#[derive(Debug, Clone, clap::Subcommand)]
pub enum SearchSubcommand {
    /// Store or clear a web search API key in the OS credential store (never in config.toml)
    Auth {
        /// Backend whose key/token to store
        #[arg(value_parser = AUTH_PROVIDERS)]
        provider: String,
        /// Read the key from the first line of stdin instead of prompting
        #[arg(long, conflicts_with = "clear")]
        stdin: bool,
        /// Remove the stored key
        #[arg(long)]
        clear: bool,
    },
    /// Install or update the default RustXNG search binary (from gitlab.com/sahenjp/rustxng-mirror)
    Setup {
        /// Install directory (default: $MEH_INSTALL_DIR or ~/.local/bin)
        #[arg(long)]
        prefix: Option<std::path::PathBuf>,
        /// Reinstall even if `rustxng` is already present
        #[arg(long)]
        force: bool,
        /// Build from source via `cargo install --git ...`
        #[arg(long)]
        from_source: bool,
    },
    /// Show RustXNG binary/daemon status and configured search backends
    Status,
}

pub fn dispatch(
    config: &AppConfig,
    command: Option<SearchSubcommand>,
    args: SearchArgs,
) -> Result<()> {
    match command {
        Some(SearchSubcommand::Auth {
            provider,
            stdin,
            clear,
        }) => {
            let store = KeyringCredentialStore::new();
            if clear || stdin {
                let stdin = std::io::stdin();
                auth(&store, &provider, clear, &mut stdin.lock())
            } else {
                eprint!("Enter {provider} API key (input hidden): ");
                let mut secret = zeroize::Zeroizing::new(read_hidden_line()?);
                eprintln!();
                let mut reader = std::io::Cursor::new(std::mem::take(&mut *secret).into_bytes());
                let result = auth(&store, &provider, false, &mut reader);
                zeroize::Zeroize::zeroize(reader.get_mut());
                result
            }
        }
        Some(SearchSubcommand::Setup {
            prefix,
            force,
            from_source,
        }) => {
            let dir = prefix.unwrap_or_else(default_install_dir);
            let msg =
                meh_orchestrator::web_search::install_rustxng_binary(&dir, force, from_source)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("{msg}");
            Ok(())
        }
        Some(SearchSubcommand::Status) => {
            show_status(config);
            Ok(())
        }
        None => run(config, args),
    }
}

fn default_install_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("MEH_INSTALL_DIR") {
        if !dir.trim().is_empty() {
            return std::path::PathBuf::from(dir);
        }
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|h| std::path::PathBuf::from(h).join(".local").join("bin"))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

fn show_status(config: &AppConfig) {
    use meh_orchestrator::web_search::{
        find_rustxng_binary, probe_rustxng_health, rustxng_version, WebSearchKeys,
    };
    let ws = &config.web_search;
    match find_rustxng_binary() {
        Some(path) => {
            let ver = rustxng_version(&path).unwrap_or_else(|| "unknown version".into());
            println!("RustXNG binary:  {} ({ver})", path.display());
        }
        None => {
            println!("RustXNG binary:  not installed (run `meh search setup`)");
        }
    }
    let healthy = probe_rustxng_health(&ws.rustxng_url);
    println!(
        "RustXNG service: {} ({})",
        ws.rustxng_url,
        if healthy {
            "running"
        } else if ws.auto_start_rustxng {
            "stopped — will auto-start on first search"
        } else {
            "stopped"
        }
    );
    println!("Primary mode:    {}", ws.provider);
    println!("Fallback order:  {}", ws.fallback_order.join(" -> "));
    println!("Auto-start:      {}", ws.auto_start_rustxng);
    let keys = WebSearchKeys::resolve(Some(&KeyringCredentialStore::new()));
    let key_state = |opt: &Option<String>| {
        if opt.is_some() {
            "configured"
        } else {
            "not set"
        }
    };
    println!(
        "API keys:        tavily={}, brave={}, exa={}, rustxng_token={}",
        key_state(&keys.tavily),
        key_state(&keys.brave),
        key_state(&keys.exa),
        key_state(&keys.rustxng)
    );
}

/// Read one line from the terminal without echoing it.
fn read_hidden_line() -> Result<String> {
    use crossterm::event::{read, Event, KeyCode, KeyEventKind, KeyModifiers};
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::stdin().lock(), &mut line)?;
        return Ok(line);
    }
    crossterm::terminal::enable_raw_mode()?;
    let mut line = String::new();
    let outcome = loop {
        match read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Err(anyhow::anyhow!("cancelled"))
                }
                KeyCode::Esc => break Err(anyhow::anyhow!("cancelled")),
                KeyCode::Backspace => {
                    line.pop();
                }
                KeyCode::Char(c) => line.push(c),
                _ => {}
            },
            Ok(Event::Paste(text)) => line.push_str(&text),
            Ok(_) => {}
            Err(error) => break Err(error.into()),
        }
    };
    crossterm::terminal::disable_raw_mode()?;
    match outcome {
        Ok(()) => Ok(line),
        Err(error) => {
            zeroize::Zeroize::zeroize(&mut line);
            Err(error)
        }
    }
}

pub fn run(config: &AppConfig, args: SearchArgs) -> Result<()> {
    let json = args.json;
    let request = request_from_args(args);
    match search_with_store(
        &config.web_search,
        Some(&KeyringCredentialStore::new()),
        &request,
    ) {
        Ok(response) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                println!("{}", response.to_text());
            }
        }
        Err(error) => {
            let message = error.to_string();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({"error": message, "attempted": error.attempted})
                    )?
                );
            }
            anyhow::bail!("{message}");
        }
    }
    Ok(())
}

pub fn request_from_args(args: SearchArgs) -> WebSearchRequest {
    WebSearchRequest {
        query: args.query.join(" "),
        provider: args.provider,
        max_results: args.max_results.map(usize::from),
        language: args.language,
        time_range: args.time_range,
        engines: args.engines,
        include_domains: args.include_domains,
        exclude_domains: args.exclude_domains,
        include_raw_content: args.raw.then_some(true),
    }
}

pub fn auth(
    store: &dyn CredentialStore,
    provider: &str,
    clear: bool,
    reader: &mut dyn std::io::BufRead,
) -> Result<()> {
    if !AUTH_PROVIDERS.contains(&provider) {
        anyhow::bail!(
            "unsupported search provider '{provider}' (expected {})",
            AUTH_PROVIDERS.join(", ")
        );
    }
    let key = web_search_credential_key(provider);
    if clear {
        store.delete_secret(&key)?;
        println!("Credential cleared for {provider} (`{key}`).");
        return Ok(());
    }
    let mut line = zeroize::Zeroizing::new(String::new());
    reader.read_line(&mut line)?;
    let secret = line.trim();
    if secret.is_empty() {
        anyhow::bail!("credential must not be empty");
    }
    store.set_secret(&key, secret)?;
    println!("Credential stored for {provider} (credential store key `{key}`).");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;
    use meh_config::credentials::InMemoryCredentialStore;
    use std::io::Cursor;

    fn search(argv: &[&str]) -> (Option<SearchSubcommand>, SearchArgs) {
        let cli = Cli::try_parse_from(argv).unwrap_or_else(|error| panic!("{argv:?}: {error}"));
        match cli.command {
            Some(Commands::Search { command, args }) => (command, args),
            other => panic!("{argv:?}: expected search, got {other:?}"),
        }
    }

    fn rejected(argv: &[&str]) -> clap::error::ErrorKind {
        match Cli::try_parse_from(argv) {
            Ok(cli) => panic!("{argv:?} should be rejected, parsed {:?}", cli.command),
            Err(error) => error.kind(),
        }
    }

    #[test]
    fn search_flags_parse_and_map_onto_the_request() {
        let argv = [
            "meh",
            "search",
            "rust",
            "async",
            "--provider",
            "tavily",
            "-n",
            "3",
            "--language",
            "ja",
            "--time-range",
            "week",
            "--include-domain",
            "a.com",
            "--include-domain",
            "b.com",
            "--exclude-domain",
            "c.com",
            "--engine",
            "g",
            "--json",
        ];
        let (command, args) = search(&argv);
        assert!(command.is_none());
        assert!(args.json);
        assert!(!args.raw);

        let request = request_from_args(args);
        assert_eq!(request.query, "rust async");
        assert_eq!(request.provider.as_deref(), Some("tavily"));
        assert_eq!(request.max_results, Some(3));
        assert_eq!(request.language.as_deref(), Some("ja"));
        assert_eq!(request.time_range.as_deref(), Some("week"));
        assert_eq!(request.include_domains, ["a.com", "b.com"]);
        assert_eq!(request.exclude_domains, ["c.com"]);
        assert_eq!(request.engines, ["g"]);
        assert_eq!(request.include_raw_content, None);
    }

    #[test]
    fn search_raw_flag_requests_raw_content() {
        let (_, args) = search(&["meh", "search", "--raw", "query"]);
        assert_eq!(request_from_args(args).include_raw_content, Some(true));
    }

    #[test]
    fn search_without_flags_leaves_config_defaults_in_charge() {
        let (_, args) = search(&["meh", "search", "query"]);
        assert!(!args.json);
        let request = request_from_args(args);
        assert_eq!(request.query, "query");
        assert_eq!(request.provider, None);
        assert_eq!(request.max_results, None);
        assert_eq!(request.language, None);
        assert_eq!(request.time_range, None);
        assert!(request.engines.is_empty());
        assert!(request.include_domains.is_empty());
        assert!(request.exclude_domains.is_empty());
        assert_eq!(request.include_raw_content, None);
    }

    #[test]
    fn search_auth_parses_as_a_subcommand_not_a_query() {
        let (command, args) = search(&["meh", "search", "auth", "tavily", "--clear"]);
        assert!(args.query.is_empty());
        match command {
            Some(SearchSubcommand::Auth {
                provider,
                stdin,
                clear,
            }) => {
                assert_eq!(provider, "tavily");
                assert!(!stdin);
                assert!(clear);
            }
            other => panic!("expected the auth subcommand, got {other:?}"),
        }

        let (command, _) = search(&["meh", "search", "auth", "brave", "--stdin"]);
        match command {
            Some(SearchSubcommand::Auth {
                provider,
                stdin,
                clear,
            }) => {
                assert_eq!(provider, "brave");
                assert!(stdin);
                assert!(!clear);
            }
            other => panic!("expected the auth subcommand, got {other:?}"),
        }
    }

    #[test]
    fn search_double_dash_searches_for_a_word_that_names_a_subcommand() {
        for argv in [
            ["meh", "search", "--", "auth", "tokens"],
            ["meh", "search", "--", "help", "wanted"],
        ] {
            let (command, args) = search(&argv);
            assert!(command.is_none(), "{argv:?}");
            assert_eq!(args.query, argv[3..], "{argv:?}");
        }
    }

    #[test]
    fn search_rejects_invalid_values_and_a_missing_query() {
        use clap::error::ErrorKind;
        assert_eq!(
            rejected(&["meh", "search", "--provider", "bing", "x"]),
            ErrorKind::InvalidValue
        );
        for count in ["0", "21"] {
            assert_eq!(
                rejected(&["meh", "search", "-n", count, "x"]),
                ErrorKind::ValueValidation,
                "-n {count}"
            );
        }
        assert_eq!(
            rejected(&["meh", "search", "--time-range", "today", "x"]),
            ErrorKind::InvalidValue
        );
        assert_eq!(
            rejected(&["meh", "search"]),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn search_auth_rejects_unknown_providers_and_conflicting_flags() {
        use clap::error::ErrorKind;
        assert_eq!(
            rejected(&["meh", "search", "auth", "bing"]),
            ErrorKind::InvalidValue
        );
        assert_eq!(
            rejected(&["meh", "search", "auth", "tavily", "--stdin", "--clear"]),
            ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn auth_stores_a_trimmed_key_and_clear_deletes_it() {
        let store = InMemoryCredentialStore::default();
        auth(&store, "tavily", false, &mut Cursor::new(" key123 \n")).unwrap();
        assert_eq!(
            store.get_secret("web_search:tavily").unwrap().as_deref(),
            Some("key123")
        );

        auth(&store, "tavily", true, &mut Cursor::new("")).unwrap();
        assert_eq!(store.get_secret("web_search:tavily").unwrap(), None);
    }

    #[test]
    fn auth_rejects_an_empty_line_without_replacing_the_stored_key() {
        let store = InMemoryCredentialStore::default();
        store.set_secret("web_search:exa", "old").unwrap();
        for input in ["", "\n", "   \n"] {
            assert!(
                auth(&store, "exa", false, &mut Cursor::new(input)).is_err(),
                "{input:?}"
            );
        }
        assert_eq!(
            store.get_secret("web_search:exa").unwrap().as_deref(),
            Some("old")
        );
    }

    #[test]
    fn auth_rejects_unknown_providers_without_storing_anything() {
        let store = InMemoryCredentialStore::default();
        for provider in ["bing", "searxng", "duckduckgo"] {
            let error = auth(&store, provider, false, &mut Cursor::new("secret\n")).unwrap_err();
            assert!(
                error.to_string().contains("unsupported search provider"),
                "{error}"
            );
            assert_eq!(
                store
                    .get_secret(&web_search_credential_key(provider))
                    .unwrap(),
                None
            );
        }
    }

    #[test]
    fn tui_request_maps_every_field() {
        let mut command = meh_tui::commands::SearchCommand {
            query: "rust async".into(),
            provider: Some("brave".into()),
            max_results: Some(7),
            language: Some("ja".into()),
            time_range: Some("month".into()),
            include_raw_content: true,
        };
        let request = tui_request(command.clone());
        assert_eq!(request.query, "rust async");
        assert_eq!(request.provider.as_deref(), Some("brave"));
        assert_eq!(request.max_results, Some(7));
        assert_eq!(request.language.as_deref(), Some("ja"));
        assert_eq!(request.time_range.as_deref(), Some("month"));
        assert!(request.engines.is_empty());
        assert!(request.include_domains.is_empty());
        assert!(request.exclude_domains.is_empty());
        assert_eq!(request.include_raw_content, Some(true));

        command.include_raw_content = false;
        assert_eq!(tui_request(command).include_raw_content, None);
    }

    #[test]
    fn search_setup_and_status_subcommands_parse() {
        let (cmd, _) = search(&["meh", "search", "status"]);
        assert!(matches!(cmd, Some(SearchSubcommand::Status)));

        let (cmd, _) = search(&[
            "meh",
            "search",
            "setup",
            "--prefix",
            "/tmp/bin",
            "--force",
            "--from-source",
        ]);
        match cmd {
            Some(SearchSubcommand::Setup {
                prefix,
                force,
                from_source,
            }) => {
                assert_eq!(prefix.as_deref(), Some(std::path::Path::new("/tmp/bin")));
                assert!(force);
                assert!(from_source);
            }
            other => panic!("expected Setup, got {other:?}"),
        }
    }
}
