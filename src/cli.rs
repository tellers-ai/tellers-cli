use clap::{Parser, Subcommand};

use crate::commands::asset::AssetArgs;
use crate::commands::project::ProjectArgs;
use crate::commands::task::TaskArgs;
use crate::commands::upload::UploadArgs;

#[derive(Parser, Debug)]
#[command(name = "tellers", version, about = "Tellers CLI", long_about = None)]
pub struct Cli {
    #[arg(long)]
    pub full_auto: bool,

    #[arg(long)]
    pub background: bool,

    /// Disable interaction (single response, no REPL; with --export-to, send
    /// without asking to confirm the full prompt).
    #[arg(long)]
    pub no_interaction: bool,

    /// Print the turn's parsed result as JSON: projects, assets and summary
    /// (no_interaction implied).
    #[arg(long)]
    pub json_response: bool,

    /// Tool(s) to enable (can be repeated). Omit for default tools.
    #[arg(long = "tool", value_name = "TOOL_ID")]
    pub tools: Vec<String>,

    /// LLM model to use (e.g. gpt-5.4-2026-03-05).
    #[arg(long, value_name = "MODEL")]
    pub llm_model: Option<String>,

    /// Have the agent do the whole job, export the project(s) to MP4, and report
    /// them on a TELLERS_EXPORT line; then download each into DIR as
    /// "<project name>.mp4" (no_interaction implied).
    #[arg(long, value_name = "DIR")]
    pub export_to: Option<std::path::PathBuf>,

    /// Rendition(s) for --export-to (360p, 480p, 720p, 1080p, 1440p, 4k). Default 1080p.
    #[arg(long = "export-rendition", value_name = "RESOLUTION", requires = "export_to")]
    pub export_renditions: Vec<String>,

    /// Replace existing files in the --export-to directory.
    #[arg(long, requires = "export_to")]
    pub export_force: bool,

    /// Interactively set json_response, no_interaction, tools, and llm_model.
    #[arg(short, long)]
    pub interactive: bool,

    #[arg()]
    pub prompt: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Sign in with a Tellers account in the browser.
    Login,
    /// Remove the saved Tellers login.
    Logout,
    /// Check whether a newer tellers release is available.
    Update,
    Asset(AssetArgs),
    Project(ProjectArgs),
    Task(TaskArgs),
    /// Upload a local file or folder to Tellers.
    Upload(UploadArgs),
}

impl Cli {
    pub fn parse() -> Self {
        <Self as clap::Parser>::parse()
    }

    pub fn print_help_and_exit() -> ! {
        use clap::CommandFactory;
        let mut cmd = Self::command();
        let _ = cmd.print_help();
        println!();
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::upload::UploadCommand;

    #[test]
    fn upload_accepts_a_path_with_or_without_the_legacy_subcommand() {
        for prefix in [&["tellers", "upload"][..], &["tellers", "upload", "upload"]] {
            let cli = Cli::try_parse_from(prefix.iter().copied().chain([
                "shoot day",
                "--dry-run",
                "--ext",
                "mp4",
                "mov",
                "--machine-readable",
            ]))
            .unwrap();
            let Some(Command::Upload(args)) = cli.command else {
                panic!("expected an upload command");
            };
            let UploadCommand::Upload(upload) = args.into_command() else {
                panic!("expected a file upload");
            };
            assert_eq!(upload.path, "shoot day");
            assert_eq!(upload.ext, ["mp4", "mov"]);
            assert!(upload.dry_run);
            assert!(upload.machine_readable);
        }
    }

    #[test]
    fn upload_still_accepts_recreate_filesystem() {
        let cli = Cli::try_parse_from([
            "tellers",
            "upload",
            "recreate-filesystem",
            "footage",
            "--dry-run",
        ])
        .unwrap();
        let Some(Command::Upload(args)) = cli.command else {
            panic!("expected an upload command");
        };
        assert!(matches!(
            args.into_command(),
            UploadCommand::RecreateFilesystem(_)
        ));
    }

    #[test]
    fn upload_requires_a_path() {
        let err = Cli::try_parse_from(["tellers", "upload", "--dry-run"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }
}
