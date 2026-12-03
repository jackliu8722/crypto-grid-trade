use std::ffi::OsString;
use std::process::ExitCode;

fn check(args: &[OsString]) -> Result<String, String> {
    if args.len() == 3 && args[0] == "status" && args[1] == "--data-dir" && !args[2].is_empty() {
        return grid_app::view::read_status(std::path::Path::new(&args[2]))
            .map(|text| text.trim_end_matches('\n').to_owned())
            .map_err(|error| error.to_string());
    }
    if args.len() != 4 || args[0] != "config" || args[1] != "check" || args[2] != "--config" {
        return Err(
            "usage: grid config check --config <file> | grid status --data-dir <path>".into(),
        );
    }
    let input = std::fs::read_to_string(&args[3])
        .map_err(|_| "cannot read configuration file".to_owned())?;
    let config = grid_app::prepare_config(&input, |name| {
        std::env::var_os(name).is_some_and(|value| !value.is_empty())
    })
    .map_err(|error| error.to_string())?;
    Ok(format!(
        "local configuration valid: {} accounts, {} strategies; exchange rules not checked",
        config.accounts.len(),
        config.strategies.len()
    ))
}

fn main() -> ExitCode {
    match check(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}
