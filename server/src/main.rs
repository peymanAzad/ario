use crate::{
    aria2::Aria2Client,
    aria2_process::{Aria2Process, Aria2ProcessConfig},
    db::Database,
    state::AppState,
};
use axum::Router;
use common::{cli::Command, server_config as config};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

mod aria2;
mod aria2_process;
mod browser_access;
mod browser_handoff;
mod browser_transfer;
mod db;
mod desktop;
mod error;
mod live_status;
mod poller;
mod proxy_probe;
mod queue_events;
mod routes;
mod routing;
mod scheduler;
mod state;

const HELP: &str = "Run the Ario download daemon powered by aria2.

Usage: ario_daemon [OPTIONS]

Options:
      --host <ADDRESS>  Loopback address to listen on [default: 127.0.0.1]
      --port <PORT>     Port to listen on [default: 47812]
      --on-login        Start only if enabled in server.toml
      --tui-managed     Allow the TUI to manage daemon shutdown
  -h, --help            Print help
  -v, --version         Print version";

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let Some(launch) =
        LaunchOptions::parse(std::env::args().skip(1))?.into_options("ario_daemon", HELP)
    else {
        return Ok(());
    };
    #[cfg(windows)]
    if launch.on_login {
        // A Run entry starts a console program with a new console by default.
        unsafe { windows_sys::Win32::System::Console::FreeConsole() };
    }
    let server_config = if launch.on_login {
        if !config::config_file_path()?.try_exists()? {
            return Ok(());
        }
        let config = config::load()?;
        if !config.settings.start_daemon_on_login {
            return Ok(());
        }
        config
    } else {
        config::load_or_create()?
    };

    let data_dir = config::config_dir()?;
    protect_data_directory(&data_dir)?;
    let db_path = data_dir.join("ario.db");
    let database = Database::open(db_path.to_str().unwrap())?;

    let download_dir = config::expand_tilde(&server_config.aria2.download_dir)?;
    std::fs::create_dir_all(&download_dir)?;
    let listen_addr = SocketAddr::new(launch.host, launch.port);
    let listener = tokio::net::TcpListener::bind(listen_addr).await?;
    let listen_addr = listener.local_addr()?;

    let mut aria2_config = Aria2ProcessConfig::new_with_random_secret(data_dir, download_dir);
    aria2_config.binary_path = server_config.aria2.binary_path.clone();
    aria2_config.rpc_port = server_config.aria2.rpc_port;
    aria2_config.configure_proxy(&server_config.settings.proxy)?;
    let proxy_endpoint = aria2_config.proxy_endpoint();
    let proxy_url = aria2_config.proxy_url().cloned();
    let browser_transfer = browser_transfer::BrowserTransfer::new(listen_addr, proxy_url.as_ref())?;

    let aria2_client = Aria2Client::new(
        aria2_config.rpc_url(),
        Some(aria2_config.rpc_secret.clone()),
    );

    let aria2_process = Arc::new(Aria2Process::new(aria2_config));
    aria2_process.start().await?;
    let supervisor = tokio::spawn(Arc::clone(&aria2_process).supervise());

    let aria2_global_options = load_aria2_global_options(&aria2_client).await;
    if aria2_global_options.is_none() {
        eprintln!(
            "warning: could not cache aria2 global options during startup; the TUI will use text fallbacks"
        );
    }

    let mut state = AppState::new(database, aria2_client, server_config, launch.tui_managed)
        .with_aria2_global_options(aria2_global_options);
    state.browser_transfer = Some(browser_transfer);
    state.proxy_reachable = proxy_endpoint.map(proxy_probe::start_reachability);
    state.proxy_data = proxy_url.as_ref().map(proxy_probe::start_data);
    tokio::spawn(poller::run(state.clone()));

    let app = router(state.clone());

    println!("ario is running on http://{listen_addr}");

    let shutdown_state = state.clone();
    let shutdown_process = Arc::clone(&aria2_process);
    let shutdown_notify = Arc::clone(&state.shutdown_notify);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal(shutdown_notify).await;
            if let Err(error) = shutdown_state.stop_event_commands().await {
                eprintln!("queue events: {error}");
            }
            println!("shutting down: stopping aria2c...");
            shutdown_process.shutdown(&shutdown_state.aria2).await;
            if let Err(e) = supervisor.await {
                eprintln!("aria2c supervisor failed: {e}");
            }
        })
        .await?;

    Ok(())
}

pub(crate) fn router(state: AppState) -> Router {
    Router::new()
        .merge(routes::downloads::router())
        .merge(routes::queues::router())
        .merge(routes::misc::router())
        .merge(routes::browser_handoffs::router())
        .merge(browser_transfer::router())
        .layer(browser_access::cors())
        .layer(axum::middleware::from_fn(
            browser_access::require_local_client,
        ))
        .with_state(state)
}

fn protect_data_directory(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
#[path = "tests/mod.rs"]
mod integration_tests;

async fn load_aria2_global_options(
    client: &Aria2Client,
) -> Option<common::finetune::Aria2GlobalOptions> {
    use std::time::Duration;
    use tokio::time::{Instant, sleep, timeout};

    const MAX_WAIT: Duration = Duration::from_secs(2);
    const RETRY_DELAY: Duration = Duration::from_millis(50);

    let deadline = Instant::now() + MAX_WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }

        match timeout(remaining, client.get_global_options()).await {
            Ok(Ok(options)) => return Some(options),
            Ok(Err(_)) => {}
            Err(_) => return None,
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        sleep(RETRY_DELAY.min(remaining)).await;
    }
}

async fn shutdown_signal(shutdown_notify: Arc<tokio::sync::Notify>) {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
        _ = shutdown_notify.notified() => {},
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LaunchOptions {
    host: IpAddr,
    port: u16,
    tui_managed: bool,
    on_login: bool,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 47812,
            tui_managed: false,
            on_login: false,
        }
    }
}

impl LaunchOptions {
    fn parse(args: impl IntoIterator<Item = String>) -> anyhow::Result<Command<Self>> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if let Some(command) = Command::from_common_arg(&arg) {
                return Ok(command);
            }
            match arg.as_str() {
                "--host" => {
                    let value = args
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("--host requires a value"))?;
                    options.host = if value.eq_ignore_ascii_case("localhost") {
                        IpAddr::V4(Ipv4Addr::LOCALHOST)
                    } else {
                        value
                            .parse()
                            .map_err(|_| anyhow::anyhow!("invalid --host: {value}"))?
                    };
                    if !options.host.is_loopback() {
                        anyhow::bail!("--host must be a loopback address");
                    }
                }
                "--port" => {
                    let value = args
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("--port requires a value"))?;
                    options.port = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("invalid --port: {value}"))?;
                    if options.port == 0 {
                        anyhow::bail!("--port must be greater than zero");
                    }
                }
                "--on-login" => options.on_login = true,
                "--tui-managed" => options.tui_managed = true,
                _ => anyhow::bail!("unknown argument: {arg}"),
            }
        }
        Ok(Command::Run(options))
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    #[test]
    fn parses_custom_managed_listener() {
        let Command::Run(options) = LaunchOptions::parse(
            ["--host", "::1", "--port", "49123", "--tui-managed"]
                .into_iter()
                .map(str::to_string),
        )
        .unwrap() else {
            panic!("expected launch options");
        };
        assert_eq!(options.host, "::1".parse::<IpAddr>().unwrap());
        assert_eq!(options.port, 49123);
        assert!(options.tui_managed);
    }

    #[test]
    fn login_daemon_is_independent_of_the_tui() {
        let Command::Run(options) = LaunchOptions::parse(["--on-login".into()]).unwrap() else {
            panic!("expected login options");
        };
        assert!(options.on_login);
        assert!(!options.tui_managed);
        assert!(!LaunchOptions::default().on_login);
    }

    #[test]
    fn rejects_non_loopback_and_unknown_arguments() {
        assert!(
            LaunchOptions::parse(["--host", "192.168.1.2"].into_iter().map(str::to_string))
                .is_err()
        );
        assert!(LaunchOptions::parse(["--wat"].into_iter().map(str::to_string)).is_err());
    }
}
