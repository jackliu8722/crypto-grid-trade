use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use adapter_binance::config::Clock;
use grid_app::control::{ControlClientError, StopOutcome, request_strategy_stop};
use grid_app::runner::{LoopExit, RunError, run_configured};

const USAGE: &str = "usage: grid config check --config <file> | grid run --config <file> | grid status --data-dir <path> | grid strategy stop --data-dir <path> --id <strategy>";

enum CommandError {
    Usage,
    Failure(u8, String),
}

fn parse_strategy_stop(args: &[OsString]) -> Result<(&OsString, &str), CommandError> {
    if args.len() != 6 || args[0] != "strategy" || args[1] != "stop" {
        return Err(CommandError::Usage);
    }
    let mut data_dir: Option<&OsString> = None;
    let mut id: Option<&OsString> = None;
    let mut index = 2;
    while index < args.len() {
        let flag = args[index].as_os_str();
        let value = &args[index + 1];
        if value.is_empty() {
            return Err(CommandError::Usage);
        }
        if flag == "--data-dir" {
            if data_dir.replace(value).is_some() {
                return Err(CommandError::Usage);
            }
        } else if flag == "--id" {
            if id.replace(value).is_some() {
                return Err(CommandError::Usage);
            }
        } else {
            return Err(CommandError::Usage);
        }
        index += 2;
    }
    let data_dir = data_dir.ok_or(CommandError::Usage)?;
    let id_os = id.ok_or(CommandError::Usage)?;
    let id_str = id_os
        .to_str()
        .ok_or_else(|| CommandError::Failure(2, "invalid strategy id".to_owned()))?;
    Ok((data_dir, id_str))
}

fn dispatch(args: &[OsString]) -> Result<String, CommandError> {
    if args.len() == 3 && args[0] == "status" && args[1] == "--data-dir" && !args[2].is_empty() {
        return grid_app::view::read_status(Path::new(&args[2]))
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
            Ok(LoopExit::SignalShutdown) => Ok("polling loop exited on signal".to_owned()),
            Ok(LoopExit::AllAccountsBlocked) | Err(RunError::AllAccountsBlocked) => Err(
                CommandError::Failure(1, "all active accounts require reopen".to_owned()),
            ),
            Err(error) => Err(CommandError::Failure(2, error.to_string())),
        };
    }
    if args.len() >= 2 && args[0] == "strategy" && args[1] == "stop" {
        let (data_dir, id) = parse_strategy_stop(args)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| CommandError::Failure(2, "cannot start async runtime".to_owned()))?;
        return match runtime.block_on(request_strategy_stop(Path::new(data_dir), id)) {
            Ok(StopOutcome::Stopped) => Ok("strategy stop complete: stopped".to_owned()),
            Ok(StopOutcome::Stopping) => {
                Ok("strategy stop requested: stopping (orders pending)".to_owned())
            }
            Ok(StopOutcome::UnknownStrategy) => {
                Err(CommandError::Failure(2, "unknown strategy".to_owned()))
            }
            Ok(StopOutcome::ReopenRequired) => Err(CommandError::Failure(
                1,
                "account requires reopen".to_owned(),
            )),
            Ok(StopOutcome::RuntimeError) => {
                Err(CommandError::Failure(2, "strategy stop failed".to_owned()))
            }
            Err(ControlClientError::RuntimeNotRunning) => {
                Err(CommandError::Failure(1, "runtime not running".to_owned()))
            }
            Err(ControlClientError::InvalidStrategyId) => {
                Err(CommandError::Failure(2, "invalid strategy id".to_owned()))
            }
            Err(_) => Err(CommandError::Failure(
                2,
                "control channel unavailable".to_owned(),
            )),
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
