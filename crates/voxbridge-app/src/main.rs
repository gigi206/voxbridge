//! voxbridge : traduction vocale temps réel (ligne de commande, jalons J1-J2).

mod incoming;
mod monitor;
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
    /// Liste les applications qui jouent du son.
    Apps,
    /// Traduit ta voix vers le micro virtuel « Micro traduit ».
    Outgoing(OutgoingArgs),
    /// Traduit le son d'une application dans ton casque.
    Incoming(IncomingArgs),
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

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    /// Original baissé pendant que la traduction parle.
    Ducked,
    /// Original laissé tel quel (routage non modifié).
    Unchanged,
    /// Traduction seule.
    Muted,
}

#[derive(Debug, clap::Args)]
struct IncomingArgs {
    /// `application.name` de l'application (voir `voxbridge apps`).
    #[arg(long)]
    app: String,
    /// Ce que tu entends du son original.
    #[arg(long, value_enum, default_value_t = ModeArg::Ducked)]
    mode: ModeArg,
    /// Niveau de l'original pendant la traduction (mode ducked), de 0 à 1.
    #[arg(long, default_value_t = 0.2)]
    level: f32,
    /// Langue de la traduction.
    #[arg(long, default_value = "fr")]
    target: String,
    /// `node.name` de la sortie (défaut : sortie par défaut).
    #[arg(long)]
    output: Option<String>,
    /// Arrêt automatique après ce nombre de secondes (essais).
    #[arg(long)]
    duration: Option<u64>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Mics => outgoing::list_mics(),
        Cmd::Apps => incoming::list_apps(),
        Cmd::Outgoing(args) => outgoing::run(args),
        Cmd::Incoming(args) => incoming::run(args),
    }
}
