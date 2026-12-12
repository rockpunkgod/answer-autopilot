use clap::Args;
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct Update {
    #[arg(long)]
    pub package: PathBuf,
    #[arg(long)]
    pub home: PathBuf,
    #[arg(long)]
    pub install_dir: PathBuf,
    #[arg(long)]
    pub backup_root: PathBuf,
    #[arg(long, default_value_t = 8770)]
    pub port: u16,
    #[arg(long)]
    pub allow_during_duty: bool,
    #[arg(long)]
    pub confirm_deploy: bool,
}
