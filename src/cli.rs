use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "resume-parser",
    version,
    about = "Layout-aware, lossless Resume Parser in Rust (PDF, Images/OCR, DOCX)"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Parse a single resume file (.pdf, .docx, .png, .jpg, .jpeg, .webp)
    Parse {
        /// Path to input resume file
        file_path: PathBuf,

        /// Output directory where parsed_resume.json and extracted images/ are saved
        #[arg(short, long, default_value = "./output")]
        output: PathBuf,

        /// Include Base64-encoded payloads for extracted images in the JSON output
        #[arg(long, default_value_t = false)]
        base64: bool,

        /// Enable optional LLM refinement for `parsed_resume` (configured via .env)
        #[arg(long, default_value_t = false)]
        llm: bool,

        /// Print the full JSON output to stdout
        #[arg(long, default_value_t = true)]
        print_json: bool,
    },

    /// Start the Axum HTTP API server (POST /parse, GET /health)
    Serve {
        /// Bind host address
        #[arg(long, env = "HOST", default_value = "0.0.0.0")]
        host: String,

        /// Bind TCP port
        #[arg(short, long, env = "PORT", default_value_t = 3000)]
        port: u16,

        /// Optional directory for saving extracted images from API uploads
        #[arg(long)]
        output_dir: Option<PathBuf>,

        /// Maximum upload size in MiB
        #[arg(long, env = "MAX_UPLOAD_MB", default_value_t = 25)]
        max_upload_mb: usize,
    },
}
