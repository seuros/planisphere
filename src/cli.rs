mod token;

use std::path::PathBuf;

pub use token::Token;

/// PostGIS-native map server
#[derive(usage_rs::Cli, Debug)]
#[usage(bin = "planisphere", version, unknown_flags = "error", args_override_self = false)]
pub struct Cli {
    /// Path to the config file
    #[usage(long, short = 'c', global, default = "planisphere.toml", env = "PLANISPHERE_CONFIG")]
    pub config: PathBuf,
    #[usage(subcommand)]
    pub command: Command,
}

#[derive(usage_rs::Subcommands, Debug)]
pub enum Command {
    /// Run the map server
    Serve,
    /// Validate config and verify the database has `PostGIS`
    Check,
    Token(Token),
}

#[cfg(test)]
mod tests;
