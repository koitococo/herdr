use std::io;
use std::path::{Path, PathBuf};

use clap::error::ErrorKind;

use crate::api::schema::{
    Method, Request, ResponseResult, SuccessResponse, WorkspaceRunCommand, WorkspaceRunParams,
};

pub(super) fn run(args: &[String]) -> io::Result<i32> {
    let mut cli = super::spec::run_command()
        .bin_name("herdr run")
        .no_binary_name(true);
    let mut matches = match cli.try_get_matches_from_mut(args) {
        Ok(matches) => matches,
        Err(error) => return super::print_clap_error(&error),
    };
    let mut command = matches
        .remove_many::<String>("command")
        .expect("required command arguments");
    let command = if matches.get_flag("shell") {
        if command.len() != 1 {
            return super::print_clap_error(&cli.error(
                ErrorKind::WrongNumberOfValues,
                "--shell requires exactly one script argument after --; quote the script",
            ));
        }
        WorkspaceRunCommand::Shell {
            script: command.next().expect("one script argument"),
        }
    } else {
        WorkspaceRunCommand::Argv {
            argv: command.collect(),
        }
    };
    let cwd = match resolve_cwd(matches.get_one::<String>("cwd").map(Path::new)) {
        Ok(cwd) => cwd,
        Err(error) => {
            return super::print_clap_error(&cli.error(ErrorKind::ValueValidation, error));
        }
    };
    let wait = matches.get_flag("wait");
    let params = WorkspaceRunParams {
        cwd,
        label: matches.remove_one::<String>("title"),
        focus: matches.get_flag("focus"),
        wait,
        command,
    };
    let response = super::send_request(&Request {
        id: "cli:run".into(),
        method: if matches.get_flag("pin") {
            Method::WorkspaceRunPinned(params)
        } else {
            Method::WorkspaceRun(params)
        },
    })?;
    if !wait || response.get("error").is_some() {
        return super::print_response(&response);
    }

    let success: SuccessResponse = serde_json::from_value(response)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    match success.result {
        // A Windows process status uses all 32 bits; process::exit takes i32.
        ResponseResult::WorkspaceRunExited { exit_code } => Ok(exit_code as i32),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a workspace_run_exited response",
        )),
    }
}

fn resolve_cwd(cwd: Option<&Path>) -> Result<String, String> {
    let path = match cwd {
        Some(path) => PathBuf::from(path),
        None => std::env::current_dir()
            .map_err(|error| format!("cannot determine the calling directory: {error}"))?,
    };
    let resolved = path.canonicalize().map_err(|error| {
        format!(
            "cannot resolve working directory {}: {error}",
            path.display()
        )
    })?;
    if !resolved.is_dir() {
        return Err(format!(
            "working directory {} is not a directory",
            path.display()
        ));
    }
    resolved
        .into_os_string()
        .into_string()
        .map_err(|_| format!("working directory {} is not valid UTF-8", path.display()))
}
