use std::sync::Arc;
use tonearm::config::{bind_guard, Config, VERSION};
use tonearm::keys::cli as keys_cli;
use tonearm::state::AppState;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = Config::from_env();

    if !args.is_empty() {
        match args[0].as_str() {
            "login" => {
                std::process::exit(tonearm::login::run().await);
            }
            "keys" => {
                keys_cli(&args[1..], config.keys_file_path());
                return;
            }
            "--version" | "-V" | "version" => {
                println!("tonearm {VERSION}");
                return;
            }
            "--help" | "-h" | "help" => {
                println!(
                    "tonearm {VERSION}\n\nUsage: tonearm [login | keys add|list|revoke ...]\n\nRun without a subcommand to start the API server."
                );
                return;
            }
            other => {
                eprintln!("unknown subcommand {other:?}\nRun `tonearm --help`.");
                std::process::exit(2);
            }
        }
    }

    if let Err(e) = bind_guard(&config) {
        eprintln!("{e}");
        std::process::exit(2);
    }

    let state = AppState::new(config.clone());
    let app = tonearm::routes::build_router(Arc::clone(&state));
    tonearm::runtime::start(Arc::clone(&state));

    let host = if config.host.is_empty() {
        "0.0.0.0".to_string()
    } else {
        config.host.clone()
    };
    let addr = format!("{host}:{}", config.port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("could not bind {addr}: {e}");
            std::process::exit(1);
        }
    };
    println!("tonearm {VERSION} listening on http://{addr}");
    if config.mock_enabled {
        println!("MOCK MODE — serving synthetic fixtures, no Chrome, no Apple");
    }

    let shutdown_state = Arc::clone(&state);
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = tokio::signal::ctrl_c().await;
    });
    if let Err(e) = server.await {
        eprintln!("server error: {e}");
    }
    shutdown_state.audio.shutdown();
    shutdown_state.store.close();
}
