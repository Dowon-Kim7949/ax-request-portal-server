use std::process::ExitCode;
use std::time::Duration;

use ax_api::attachments::Files;
use ax_api::cli::{Cli, Command};
use ax_api::{AppState, Config, db, router};
use clap::Parser;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

type BoxError = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // PostgreSQL NOTICEs (e.g. "relation _sqlx_migrations already exists,
    // skipping" on every migration run) are noise at info level.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"))
        .add_directive("sqlx::postgres::notice=warn".parse().expect("a valid directive"));
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).init();

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), BoxError> {
    if let Some(Command::Runner) = cli.command {
        let config = ax_api::config::RunnerConfig::from_env()?;
        ax_api::runner::Runner::new(config).run().await;
        return Ok(());
    }
    let config = Config::from_env()?;
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(config).await,
        Command::Migrate => {
            db::migrate(&connect(&config)?).await?;
            println!("migrations applied");
            Ok(())
        }
        Command::Runner => unreachable!("handled above"),
        Command::User(command) => {
            let pool = connect(&config)?;
            db::migrate(&pool).await?;
            ax_api::cli::run_user(&pool, command).await
        }
    }
}

fn connect(config: &Config) -> Result<PgPool, BoxError> {
    let url = config.database_url.as_deref().ok_or("DATABASE_URL is not set")?;
    Ok(PgPoolOptions::new().max_connections(10).acquire_timeout(Duration::from_secs(3)).connect_lazy(url)?)
}

async fn serve(config: Config) -> Result<(), BoxError> {
    let db = match config.database_url {
        Some(_) => {
            let pool = connect(&config)?;
            db::migrate(&pool).await?;
            Some(pool)
        }
        None => {
            tracing::warn!("DATABASE_URL is not set; running without a database");
            None
        }
    };

    if let Some(pool) = &db {
        let known: bool = sqlx::query_scalar("select exists (select 1 from pg_timezone_names where name = $1)")
            .bind(&config.time_zone.0)
            .fetch_one(pool)
            .await?;
        if !known {
            return Err(format!("AX_TIME_ZONE is not a time zone PostgreSQL knows: {:?}", config.time_zone.0).into());
        }
    }
    std::fs::create_dir_all(&config.upload_dir)
        .map_err(|error| format!("AX_UPLOAD_DIR {:?} cannot be used: {error}", config.upload_dir))?;
    let file_key = match &db {
        Some(pool) => ax_api::attachments::signing_key(pool).await?,
        None => ax_api::attachments::random_key(),
    };
    let files = Files::new(&config.upload_dir, &config.public_path, file_key);
    if config.ai.provider == "stub" && config.ai.runner_token.is_none() && config.ai.anthropic.connected() {
        tracing::warn!("an Anthropic key is set but AX_AI_PROVIDER is stub: no AI task uses it");
    }
    if let (Some(_), Some(_)) = (&db, &config.ai.runner_token) {
        tracing::info!("AI jobs wait for a runner (AX_RUNNER_TOKEN is set)");
    } else if let Some(pool) = &db {
        // The configuration allows only these two.
        if config.ai.provider == "anthropic" {
            let claude = ax_api::ai::claude::ClaudeProvider::new(config.ai.anthropic.clone());
            ax_api::ai::jobs::spawn(pool.clone(), claude, config.ai.clone());
        } else {
            ax_api::ai::jobs::spawn(pool.clone(), ax_api::ai::StubProvider, config.ai.clone());
        }
        tracing::info!(provider = %config.ai.provider, "AI worker started");
    }
    if let Some(pool) = &db {
        // Merges are this server's, whoever takes the AI's jobs.
        let merger = ax_api::releases::Merger {
            http: reqwest::Client::new(),
            api: config.github.api.clone(),
            settings: config.merge.clone(),
        };
        if merger.settings.token.is_none() {
            tracing::warn!(
                "AX_GITHUB_MERGE_TOKEN is not set: a confirmed request is not merged and goes back to its developer"
            );
        }
        ax_api::releases::spawn(pool.clone(), merger);
    }
    let state = AppState {
        db,
        sessions: config.sessions,
        setup_links: config.setup_links,
        login: config.login,
        time_zone: config.time_zone.clone(),
        ai: config.ai.clone(),
        drafts: config.drafts,
        files,
        claude: (config.ai.provider == "anthropic")
            .then(|| ax_api::ai::claude::ClaudeProvider::new(config.ai.anthropic.clone())),
        github: config.github.clone(),
        http: reqwest::Client::new(),
    };
    let app = router(state, &config);
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!(
        addr = %config.bind,
        base_path = %config.base_path,
        contract = ax_contract::source_commit(),
        "listening"
    );
    axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
}

/// Ctrl-C, or SIGTERM from `docker stop`.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}
