use std::ffi::OsString;
use std::process::ExitCode;

use adapter_binance::config::Clock;
use grid_app::runner::{LoopExit, RunError, run_configured};

const USAGE: &str = "usage: grid config check --config <file> | grid run --config <file> | grid status --data-dir <path>";

enum CommandError {
    Usage,
    Failure(u8, String),
}

fn dispatch(args: &[OsString]) -> Result<String, CommandError> {
    if args.len() == 3 && args[0] == "status" && args[1] == "--data-dir" && !args[2].is_empty() {
        return grid_app::view::read_status(std::path::Path::new(&args[2]))
            .map(|text| text.trim_end_matches('\n').to_owned())
            .map_err(|error| CommandError::Failure(2, error.to_string()));
    }
    if args.len() == 4 && args[0] == "config" && args[1] == "check" && args[2] == "--config" {
        let input = std::fs::read_to_string(&args[3])
            .map_err(|_| CommandError::Failure(2, "cannot read configuration file".to_owned()))?;
        let config = grid_app::prepare_config(&input, |name| {
            std::env::var_os(name).is_some_and(|value| !value.is_empty())
        })
        .map_err(|error| CommandError::Failure(2, error.to_string()))?;
        return Ok(format!(
            "local configuration valid: {} accounts, {} strategies; exchange rules not checked",
            config.accounts.len(),
            config.strategies.len()
        ));
    }
    if args.len() == 3 && args[0] == "run" && args[1] == "--config" && !args[2].is_empty() {
        let input = std::fs::read_to_string(&args[2])
            .map_err(|_| CommandError::Failure(2, "cannot read configuration file".to_owned()))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| CommandError::Failure(2, "cannot start async runtime".to_owned()))?;
        return match runtime.block_on(run_configured(
            &input,
            |name| std::env::var(name).ok(),
            Clock::system(),
        )) {
            Ok(LoopExit::Idle) => Ok("polling loop idle: no active strategies".to_owned()),
            Ok(LoopExit::StoppedByCaller) => Ok("polling loop stopped".to_owned()),
            Ok(LoopExit::AllAccountsBlocked) | Err(RunError::AllAccountsBlocked) => Err(
                CommandError::Failure(1, "all active accounts require reopen".to_owned()),
            ),
            Err(error) => Err(CommandError::Failure(2, error.to_string())),
        };
    }
    Err(CommandError::Usage)
}

fn main() -> ExitCode {
    match dispatch(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(CommandError::Usage) => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Err(CommandError::Failure(code, message)) => {
            eprintln!("{message}");
            ExitCode::from(code)
        }
    }
}
