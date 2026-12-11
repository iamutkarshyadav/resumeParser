use anyhow::Result;
use clap::Parser;
use std::net::SocketAddr;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

use resume_parser::api::{build_router, AppState};
use resume_parser::cli::{Cli, Commands};
use resume_parser::{parse_file, ParseOptions};

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();

    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Parse {
            file_path,
            output,
            base64,
            llm,
            print_json,
        } => {
            let opts = ParseOptions {
                output_dir: Some(output.clone()),
                include_base64: base64,
                use_llm: llm,
            };
            let result = parse_file(&file_path, &opts).await?;
            if print_json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                eprintln!(
                    "Parsed {} ({} page(s), backend={}) -> {}",
                    file_path.display(),
                    result.raw_document.page_count,
                    result.raw_document.parser_backend,
                    output.join("parsed_resume.json").display()
                );
            }
        }
        Commands::Serve {
            host,
            port,
            output_dir,
            max_upload_mb,
        } => {
            let addr: SocketAddr = format!("{host}:{port}").parse()?;
            let app = build_router(
                AppState {
                    default_output_dir: output_dir,
                },
                max_upload_mb,
            );
            let listener = tokio::net::TcpListener::bind(addr).await?;
            tracing::info!("Resume Parser HTTP server listening on http://{addr}");
            axum::serve(listener, app).await?;
        }
    }

    Ok(())
}
