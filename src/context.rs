//! What a run reads from the process once at startup. Commands take this
//! instead of reading the environment, so tests build one by hand and never
//! call `set_var`.

use std::sync::{Arc, Mutex};

use crate::cli::VERSION;
use crate::config::env::{EnvSnapshot, Platform};
use crate::config::file::{LoadedConfig, read_config};
use crate::config::paths::Paths;
use crate::error::CliError;
use crate::logger::Logger;
use crate::output;
use crate::util::lock_mutex;

pub struct Context {
    pub env: EnvSnapshot,
    pub platform: Platform,
    pub paths: Paths,
    /// Shared with the HTTP client, which logs every request in debug mode.
    pub logger: Arc<Logger>,
    pub stdout_is_tty: bool,
    /// Prompts need a terminal on both ends.
    pub stdin_is_tty: bool,
    /// `None` off a terminal.
    pub terminal_columns: Option<usize>,
    /// One-shot cache for the config read during startup (`debug_default`) so
    /// `Session::open` does not re-read and re-parse `jenkins-cli-config.json`.
    cached_config: Mutex<Option<Option<LoadedConfig>>>,
}

impl Context {
    pub fn from_process() -> Context {
        let env = EnvSnapshot::from_process();
        let platform = Platform::current();
        let paths = Paths::resolve(&env, platform);
        let logger = Arc::new(Logger::new(paths.config_dir.clone(), VERSION));
        let stdout_is_tty = output::stdout_is_terminal();
        Context {
            env,
            platform,
            paths,
            logger,
            stdout_is_tty,
            stdin_is_tty: output::stdin_is_terminal(),
            terminal_columns: if stdout_is_tty {
                output::terminal_columns()
            } else {
                None
            },
            cached_config: Mutex::new(None),
        }
    }

    pub fn stash_config(&self, loaded: Option<LoadedConfig>) {
        *lock_mutex(&self.cached_config) = Some(loaded);
    }

    pub fn take_or_read_config(&self) -> Result<Option<LoadedConfig>, CliError> {
        if let Some(loaded) = lock_mutex(&self.cached_config).take() {
            return Ok(loaded);
        }
        read_config(&self.paths.config_file())
    }
}
