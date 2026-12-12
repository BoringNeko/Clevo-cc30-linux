//! `clevo-cc` entry point.

use std::process::ExitCode;

use clap::Parser;

use clevo_cc_cli::commands;
use clevo_cc_cli::{build_transport, Cli, Commands, TransportChoice};

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Diagnostics must remain usable when the selected backend cannot connect.
    if matches!(cli.command, Commands::Doctor { .. }) {
        let stdout = std::io::stdout();
        return match clevo_cc_cli::doctor::run(&cli, &mut stdout.lock()) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    // Local TOML configuration commands never need hardware or D-Bus access.
    if let Commands::Config(config) = &cli.command {
        let stdout = std::io::stdout();
        return match commands::run_config(config, &mut stdout.lock()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    // Local hotkey utilities (list, devices, init-config, validate, notify) need no clevod bus.
    if let Commands::Hotkey(hotkey) = &cli.command {
        let stdout = std::io::stdout();
        match clevo_cc_cli::hotkey::run_local(hotkey, &mut stdout.lock()) {
            Ok(true) => return ExitCode::SUCCESS,
            Ok(false) => {}
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let result = if cli.transport == TransportChoice::Dbus {
        run_dbus(&cli)
    } else {
        match build_transport(&cli) {
            Ok(transport) => {
                let stdout = std::io::stdout();
                let mut out = stdout.lock();
                run(&cli, transport.as_ref(), &mut out)
            }
            Err(err) => Err(err),
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    cli: &Cli,
    transport: &dyn clevo_transport::Transport,
    out: &mut dyn std::io::Write,
) -> Result<(), clevo_cc_cli::CliError> {
    match &cli.command {
        Commands::Doctor { .. } => commands::run_doctor(transport, out),
        Commands::Capabilities => {
            let caps = commands::read_capabilities(transport)?;
            commands::print_capabilities(&caps, out)?;
            Ok(())
        }
        Commands::Fan(fan) => commands::run_fan(transport, fan, out),
        Commands::Profile(profile) => commands::run_profile(transport, profile, out),
        Commands::Power(power) => commands::run_power(transport, power, out),
        Commands::Mux(mux) => commands::run_mux(transport, mux, out),
        Commands::Config(config) => commands::run_config(config, out),
        Commands::Hotkey(_) => Err(clevo_cc_cli::CliError::Invalid(
            "hotkey trigger/watch requires --transport dbus so hardware writes stay authorized through clevod".into(),
        )),
    }
}

fn run_dbus(cli: &Cli) -> Result<(), clevo_cc_cli::CliError> {
    let client = clevo_cc_cli::dbus::DbusClient::connect(cli.dbus_session)?;
    let watch = match &cli.command {
        Commands::Fan(clevo_cc_cli::FanCommand::Watch {
            interval_ms,
            count,
            json,
        }) => Some((*interval_ms, *count, *json)),
        _ => None,
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    commands::run_dbus(&client, &cli.command, watch, &mut out)
}
