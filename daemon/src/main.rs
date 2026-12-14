//! gemfix: `gemfix` abre a sessão interativa; `fix`, `watch`, `ask` e `status` rodam direto.

use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use std::sync::Arc;

use gemfix::agent::{Options, Session, Target};
use gemfix::api::{self, Api, ApiConfig, OpencodeMajor};
use gemfix::apply::ApprovalMode;
use gemfix::bridge::{Bridge, BridgeConfig};
use gemfix::cli::{Cli, Command};
use gemfix::config::{self, Config};
use gemfix::mock::MockExtension;
use gemfix::repl::App;
use gemfix::ui::TermUi;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("erro: {e:#}");
            ExitCode::from(2)
        }
    }
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    if let Some(level) = std::env::var("GEMFIX_LOG").ok().and_then(|v| v.parse::<tracing::Level>().ok()) {
        tracing_subscriber::fmt().with_max_level(level).with_writer(std::io::stderr).init();
    }
    let config_path = config::config_path();
    let cfg = config::load_or_create(&config_path)?;
    let port = cli.port.unwrap_or(cfg.port);

    if let Some(Command::Status { token }) = &cli.command {
        return status(&cfg, &config_path, port, *token);
    }

    if let Some(Command::Token) = &cli.command {
        println!("{}", cfg.token);
        return Ok(ExitCode::SUCCESS);
    }

    let api_port = cli.api_port.unwrap_or(cfg.api_port);
    if let Some(Command::OpencodeConfig { v1 }) = &cli.command {
        let major = if *v1 { OpencodeMajor::V1 } else { OpencodeMajor::V2 };
        println!("{}", serde_json::to_string_pretty(&api::opencode_config(&format!("http://127.0.0.1:{api_port}/v1"), &cfg.token, major))?);
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(Command::Serve) = &cli.command {
        return serve(&cfg, port, api_port).await;
    }

    let root = project_root(&cli)?;
    if let Some(Command::Opencode { args }) = &cli.command {
        return opencode(&cfg, port, api_port, &root, args).await;
    }
    if let Some(Command::Claude { args }) = &cli.command {
        return claude(&cfg, port, api_port, &root, args).await;
    }
    let opts = options(&cli, &cfg, root);
    let mut bcfg = BridgeConfig::new(port, cfg.token.clone());
    bcfg.reconnect_wait = Duration::from_secs(30);
    let bridge = Bridge::bind(bcfg).await.map_err(|e| {
        if format!("{e:#}").contains("in use") {
            anyhow::anyhow!("a porta {port} já está em uso (outro gemfix aberto?). Feche-o ou use --port")
        } else {
            e
        }
    })?;
    let _mock = cli.mock.then(|| MockExtension::echo(bridge.url()));

    let session = Session::default();
    // Ctrl-C vira um pedido de parada: o ciclo termina a etapa em andamento, nunca no meio de gravar e verificar.
    let cancel = session.cancel.clone();
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            cancel.store(true, Ordering::SeqCst);
        }
    });
    let mut app = App { opts, bridge, session, ui: TermUi::new(), config_path };

    match cli.command {
        None | Some(Command::Chat) => app.chat().await?,
        Some(Command::Watch) => app.watch().await?,
        Some(Command::Ask { text }) => {
            let answer = app.ask(&text.join(" ")).await?;
            println!("{answer}");
        }
        Some(Command::Fix { target }) => {
            let report = app.fix(target.as_deref().map(Target::parse)).await?;
            return Ok(if report.remaining == 0 && report.aborted.is_none() { ExitCode::SUCCESS } else { ExitCode::from(1) });
        }
        Some(Command::Status { .. } | Command::Token | Command::Serve | Command::Opencode { .. } | Command::Claude { .. } | Command::OpencodeConfig { .. }) => unreachable!("tratado acima"),
    }
    Ok(ExitCode::SUCCESS)
}

/// Sobe a ponte da extensão e o servidor compatível com a OpenAI.
async fn start_servers(cfg: &Config, port: u16, api_port: u16, verbose: bool, root: &std::path::Path) -> Result<(Arc<Bridge>, Api)> {
    let mut bcfg = BridgeConfig::new(port, cfg.token.clone());
    bcfg.reconnect_wait = Duration::from_secs(30);
    let bridge = Arc::new(Bridge::bind(bcfg).await.map_err(|e| {
        if format!("{e:#}").contains("in use") {
            anyhow::anyhow!("a porta {port} já está em uso (outro gemfix aberto?). Feche-o ou use --port")
        } else {
            e
        }
    })?);
    let api = Api::start(
        bridge.clone(),
        ApiConfig { addr: SocketAddr::from(([127, 0, 0, 1], api_port)), token: cfg.token.clone(), ask_timeout: Duration::from_secs(cfg.api_timeout_s), verbose, root: root.to_path_buf() },
    )
    .await
    .map_err(|e| {
        if format!("{e:#}").contains("in use") {
            anyhow::anyhow!("a porta {api_port} da API já está em uso (outro gemfix serve?). Feche-o ou use --api-port")
        } else {
            e
        }
    })?;
    Ok((bridge, api))
}

/// `gemfix serve`: fica de pé até Ctrl-C.
async fn serve(cfg: &Config, port: u16, api_port: u16) -> Result<ExitCode> {
    let root = std::env::current_dir().context("não consegui ler a pasta atual")?;
    let (bridge, api) = start_servers(cfg, port, api_port, true, &root).await?;
    println!("gemfix serve {}", env!("CARGO_PKG_VERSION"));
    println!("  API (OpenAI): {}   apiKey: o token de `gemfix token`", api.base_url());
    println!("  extensão:     ws://127.0.0.1:{port}   (cole o token no popup da extensão)");
    println!("  modelo:       {}", api::MODEL_ID);
    println!("Para abrir o opencode já configurado: gemfix opencode. Ctrl-C para sair.\n");
    let mut connected = bridge.is_connected();
    println!("extensão: {}", if connected { "conectada" } else { "aguardando conexão…" });
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(ExitCode::SUCCESS),
            _ = tick.tick() => {
                let now = bridge.is_connected();
                if now != connected {
                    connected = now;
                    println!("extensão: {}", if now { "conectada" } else { "desconectada" });
                }
            }
        }
    }
}

/// Os `opencode` instalados, o v2 (app Desktop) antes do v1 (PATH). `GEMFIX_OPENCODE` força um caminho.
fn opencode_candidates() -> Vec<PathBuf> {
    if let Some(forced) = std::env::var_os("GEMFIX_OPENCODE") {
        return vec![PathBuf::from(forced)];
    }
    let mut found = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let versions = PathBuf::from(home).join("Library/Application Support/ai.opencode.desktop/cli");
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(versions).into_iter().flatten().flatten().map(|e| e.path()).collect();
        dirs.sort();
        found.extend(dirs.into_iter().rev().map(|d| d.join("opencode-cli")).filter(|p| p.is_file()));
    }
    found.extend(find_in_path("opencode"));
    found
}

/// O primeiro candidato que responde a `--version`, e a geração dele.
fn pick_opencode() -> Option<(PathBuf, OpencodeMajor)> {
    opencode_candidates().into_iter().find_map(|exe| {
        let out = std::process::Command::new(&exe).arg("--version").output().ok().filter(|o| o.status.success())?;
        Some((exe, OpencodeMajor::from_version(&String::from_utf8_lossy(&out.stdout))))
    })
}

/// Subcomandos do opencode v2: `--standalone` vai depois deles; sem subcomando (a TUI), vai antes de tudo.
const V2_SUBCOMMANDS: [&str; 14] = ["run", "models", "mcp", "auth", "session", "stats", "mini", "debug", "api", "acp", "plugin", "service", "upgrade", "uninstall"];

fn opencode_args(major: OpencodeMajor, args: &[String]) -> Vec<String> {
    let mut out = args.to_vec();
    // O v2 conversa com um serviço em segundo plano, que não enxerga a nossa configuração: com `--standalone` ele sobe
    // o próprio servidor, dentro deste processo, já com ela.
    if major == OpencodeMajor::V2 && !out.iter().any(|a| a == "--standalone" || a == "--server") {
        let at = if out.first().is_some_and(|a| V2_SUBCOMMANDS.contains(&a.as_str())) { 1 } else { 0 };
        out.insert(at, "--standalone".to_string());
    }
    out
}

/// `gemfix opencode`: o servidor sobe junto, a configuração vai por variável de ambiente (nenhum arquivo seu muda) e o
/// opencode abre na pasta atual. Prefere o opencode v2 (app Desktop); sem ele, usa o v1.
async fn opencode(cfg: &Config, port: u16, api_port: u16, root: &std::path::Path, args: &[String]) -> Result<ExitCode> {
    let (exe, major) = pick_opencode().context("não achei o `opencode` (instale o app OpenCode Desktop ou: brew install sst/tap/opencode; ou aponte um com GEMFIX_OPENCODE=/caminho)")?;
    let api_addr = SocketAddr::from(([127, 0, 0, 1], api_port));
    // Se já há um `gemfix serve` rodando, é nele que o opencode se liga.
    let _servers = if TcpStream::connect_timeout(&api_addr, Duration::from_millis(300)).is_ok() {
        eprintln!("gemfix: usando o `gemfix serve` que já está rodando em {api_addr}");
        None
    } else {
        Some(start_servers(cfg, port, api_port, false, root).await?)
    };
    let config = api::opencode_config(&format!("http://{api_addr}/v1"), &cfg.token, major);
    let status = tokio::process::Command::new(exe)
        .args(opencode_args(major, args))
        .current_dir(root)
        .env("OPENCODE_CONFIG_CONTENT", config.to_string())
        .status()
        .await
        .context("não consegui abrir o opencode")?;
    Ok(ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8))
}

/// `gemfix claude`: o servidor sobe junto e o Claude Code abre na pasta atual, apontado para ele (nada seu muda). A
/// Anthropic não suporta rotear o Claude Code para outro modelo: pode haver arestas.
async fn claude(cfg: &Config, port: u16, api_port: u16, root: &std::path::Path, args: &[String]) -> Result<ExitCode> {
    let exe = std::env::var_os("GEMFIX_CLAUDE").map(PathBuf::from).or_else(|| find_in_path("claude")).context("não achei o `claude` no PATH (ou aponte um com GEMFIX_CLAUDE=/caminho)")?;
    let api_addr = SocketAddr::from(([127, 0, 0, 1], api_port));
    let _servers = if TcpStream::connect_timeout(&api_addr, Duration::from_millis(300)).is_ok() {
        if !server_speaks_messages(api_addr) {
            anyhow::bail!("já há um gemfix rodando em {api_addr}, mas de uma versão anterior (ele não conhece o formato do Claude Code e devolveria 404). Feche-o (Ctrl-C no `gemfix opencode` ou `gemfix serve` que está aberto) e rode `gemfix claude` de novo");
        }
        eprintln!("gemfix: usando o `gemfix serve` que já está rodando em {api_addr}");
        None
    } else {
        Some(start_servers(cfg, port, api_port, false, root).await?)
    };
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(gemfix::claude::claude_args(args)).current_dir(root);
    for key in gemfix::claude::CLAUDE_REMOVED_ENV {
        cmd.env_remove(key);
    }
    for (key, value) in gemfix::claude::claude_env(&format!("http://{api_addr}"), &cfg.token) {
        cmd.env(key, value);
    }
    let status = cmd.status().await.context("não consegui abrir o claude")?;
    Ok(ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8))
}

/// Pergunta ao servidor em execução (`GET /health`) se ele entende o formato do Claude Code.
fn server_speaks_messages(addr: SocketAddr) -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let req = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    let mut text = String::new();
    s.write_all(req.as_bytes()).ok().and_then(|()| s.read_to_string(&mut text).ok()).is_some() && api::health_supports_messages(&text)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

fn project_root(cli: &Cli) -> Result<PathBuf> {
    let dir = match &cli.project {
        Some(p) => p.clone(),
        None => std::env::current_dir()?,
    };
    // Qualquer pasta serve para conversar; só os comandos que rodam o cargo exigem um projeto Rust.
    dir.canonicalize().with_context(|| format!("projeto inválido: {}", dir.display()))
}

fn options(cli: &Cli, cfg: &Config, root: PathBuf) -> Options {
    let mut o = Options::new(root);
    o.mode = if cli.dry_run { ApprovalMode::DryRun } else { cfg.mode };
    o.yes = cli.yes;
    o.max_attempts = cli.max_attempts.unwrap_or(cfg.max_attempts).max(1);
    o.slice.max_context_lines = cli.max_context_lines.unwrap_or(cfg.max_context_lines);
    o.auto_allow = cfg.auto_allow.clone();
    o.ask_timeout = Duration::from_secs(cfg.ask_timeout_s);
    o.check.clippy = cfg.clippy;
    o
}

fn status(cfg: &Config, path: &std::path::Path, port: u16, show_token: bool) -> Result<ExitCode> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let in_use = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok();
    println!("gemfix {}", env!("CARGO_PKG_VERSION"));
    println!("configuração: {}", path.display());
    println!("porta:        {port} ({})", if in_use { "em uso: provavelmente um gemfix aberto" } else { "livre" });
    println!("modo:         {:?}", cfg.mode);
    println!("tentativas:   {} por erro; contexto: {} linhas", cfg.max_attempts, cfg.max_context_lines);
    println!("allowlist do modo auto: {}", cfg.auto_allow.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
    if show_token {
        println!("token:        {}", cfg.token);
    } else {
        println!("token:        {}… (`gemfix token` imprime inteiro)", &cfg.token[..6]);
    }
    println!("a extensão conecta em ws://127.0.0.1:{port}/?token=<token>");
    Ok(ExitCode::SUCCESS)
}
