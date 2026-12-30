//! Explicit-path CLI, remote client and single-writer hub.
use clap::{Args, Parser, Subcommand};
use std::{ffi::OsString, path::PathBuf, process::ExitCode};
use tidetable_core::{
    agents::{Agents, Tiers},
    commands::{self, Output},
    convert,
    mutations::Mutation,
    schedule::default_owner,
    sidebar, validation, Result, TextOutput, Todo,
};

#[derive(Parser)]
#[command(name = "tidetable", version=concat!(env!("CARGO_PKG_VERSION")," (rust)"))]
struct Cli {
    /// Force local file handling even when a server is configured.
    #[arg(long)]
    local: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct JsonFile {
    file: PathBuf,
    #[arg(long, required = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Command {
    #[cfg(feature = "hub")]
    Serve(tidetable_core::hub::Serve),
    Ready {
        #[command(flatten)]
        input: JsonFile,
        #[arg(long)]
        disjoint: bool,
    },
    Next {
        #[command(flatten)]
        input: JsonFile,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        no_resume: bool,
        #[arg(long)]
        disjoint: bool,
    },
    List(JsonFile),
    Deps {
        #[command(flatten)]
        input: JsonFile,
        id: String,
    },
    Parallel(JsonFile),
    History {
        #[command(flatten)]
        input: JsonFile,
        #[arg(long)]
        task: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    Conflicts(JsonFile),
    Release {
        #[command(flatten)]
        input: JsonFile,
        phase: Option<String>,
    },
    Sidebar {
        file: PathBuf,
        #[arg(long, default_value_t = 80)]
        width: i32,
        #[arg(long, default_value_t = 40)]
        height: i32,
        #[arg(long)]
        json: bool,
    },
    Convert {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    Validate {
        file: PathBuf,
        #[arg(long)]
        schema_only: bool,
    },
    Agents(Agents),
    // Mutation already owns these verbs and their argument checks. Split
    // out the explicit path before passing the rest to its parser.
    #[command(external_subcommand)]
    Transition(Vec<OsString>),
}

fn run(command: Command) -> Result<TextOutput> {
    use Command::*;
    let output = match command {
        #[cfg(feature = "hub")]
        Serve(opts) => {
            return Ok(match opts.run() {
                Ok(()) => TextOutput {
                    text: String::new(),
                    exit_code: 0,
                },
                Err(e) => TextOutput {
                    text: format!("Error: {e}"),
                    exit_code: 1,
                },
            })
        }
        Ready { input, disjoint } => {
            let todo = Todo::load(&input.file)?;
            commands::ready(&todo, &Tiers::resolve(&todo, input.file)?, disjoint)
        }
        Next {
            input,
            owner,
            no_resume,
            disjoint,
        } => {
            let todo = Todo::load(&input.file)?;
            let owner = owner
                .filter(|s| !s.is_empty())
                .unwrap_or_else(default_owner);
            commands::next(
                &todo,
                &Tiers::resolve(&todo, input.file)?,
                &owner,
                !no_resume,
                disjoint,
            )
        }
        List(input) => commands::list(&Todo::load(input.file)?),
        Deps { input, id } => commands::deps(&Todo::load(input.file)?, &id),
        Parallel(input) => {
            let todo = Todo::load(&input.file)?;
            commands::parallel(&todo, &Tiers::resolve(&todo, input.file)?)
        }
        History { input, task, limit } => commands::history(input.file, task.as_deref(), limit)?,
        Conflicts(input) => commands::conflicts(&input.file)?,
        Release { input, phase } => {
            return commands::release(&Todo::load(&input.file)?, &input.file, phase.as_deref())
        }
        Sidebar {
            file,
            width,
            height,
            json,
        } => {
            let output = commands::sidebar(file, width, height)?;
            if !json {
                return Ok(TextOutput {
                    text: sidebar::render_sidebar(&output.json, width),
                    exit_code: 0,
                });
            }
            output
        }
        Convert { file, output } => return convert::convert(&Todo::load(file)?, output.as_deref()),
        Validate { file, schema_only } => return validation::validate(file, schema_only),
        Agents(args) => return args.run(),
        Transition(mut args) => {
            if args.len() < 2 || args[1].to_string_lossy().starts_with('-') {
                return Ok(TextOutput {
                    text: "Error: expected a command and an explicit todo file".into(),
                    exit_code: 2,
                });
            }
            let file = args.remove(1);
            let args = std::iter::once(OsString::from("tidetable")).chain(args);
            return Mutation::parse_from(args).run(file);
        }
    };
    let Output { json, exit_code } = output;
    Ok(TextOutput {
        text: serde_json::to_string_pretty(&json).unwrap(),
        exit_code,
    })
}

fn main() -> ExitCode {
    #[cfg(feature = "hub")]
    if let Some(code) = tidetable_core::hub::remote::dispatch() {
        return code.into();
    }
    let cli = Cli::parse();
    if !cli.local
        && !matches!(
            std::env::args_os()
                .nth(1)
                .as_deref()
                .and_then(std::ffi::OsStr::to_str),
            Some("serve")
        )
        && !std::env::args_os()
            .nth(2)
            .is_some_and(|p| std::path::Path::new(&p).is_file())
    {
        eprintln!("error: --local is required for local commands");
        return ExitCode::from(2);
    }
    let mut out = run(cli.command).unwrap_or_else(|e| TextOutput {
        text: format!("Error: {e}"),
        exit_code: 1,
    });
    if !out.text.ends_with('\n') {
        out.text.push('\n');
    }
    // Python's redirected stdout uses the platform line separator.
    #[cfg(windows)]
    {
        out.text = out.text.replace('\n', "\r\n");
    }
    print!("{}", out.text);
    out.exit_code.into()
}
