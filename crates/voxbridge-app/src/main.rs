//! voxbridge : traduction vocale temps réel (ligne de commande, jalon J1).

mod outgoing;
mod secrets;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(name = "voxbridge", about = "Traduction vocale temps réel")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Liste les micros (sources audio) disponibles.
    Mics,
    /// Traduit ta voix vers le micro virtuel « Micro traduit ».
    Outgoing(OutgoingArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum EngineArg {
    Hibiki,
    Gemini,
}

#[derive(Debug, clap::Args)]
struct OutgoingArgs {
    #[arg(long, value_enum)]
    engine: EngineArg,
    /// `node.name` du micro (défaut : source par défaut).
    #[arg(long)]
    mic: Option<String>,
    /// Langue de la traduction.
    #[arg(long, default_value = "en")]
    target: String,
    /// Langue parlée (Hibiki : fr par défaut ; Gemini : détection automatique).
    #[arg(long)]
    source: Option<String>,
    /// Ressemblance de la voix pour Hibiki (1 = sans guidance).
    #[arg(long, default_value_t = 3.0)]
    cfg: f32,
    /// Arrêt automatique après ce nombre de secondes (essais).
    #[arg(long)]
    duration: Option<u64>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Mics => outgoing::list_mics(),
        Cmd::Outgoing(args) => outgoing::run(args),
    }
}
