//! `streamlens-cli`: the analyzer for the terminal, scripts and agents.

mod blocks;
mod check;
mod columns;
mod frame;
mod frames;
mod headers;
mod image;
mod info;
mod output;
mod select;
mod stream;

use std::process::ExitCode;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

use output::Failure;

const EXIT_CODES: &str = "\
Exit codes:
  0  done
  1  check found errors (with --strict: or warnings)
  2  wrong arguments, or a frame that the stream does not have
  3  the file or the frame cannot be read, or the image not written";

/// Analyzes H.264 and H.265 streams.
///
/// Results go to stdout, everything else to stderr.
#[derive(Parser)]
#[command(name = "streamlens-cli", version, after_help = EXIT_CODES)]
struct Cli {
    /// Print JSON with the same names as the text. Unknown values are null
    #[arg(long, global = true)]
    json: bool,
    /// Print the messages of the decoders, too
    #[arg(long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// What the stream is: format, size, frame rate, number of problems
    Info(info::InfoArgs),
    /// What is wrong with it: damage, lost pictures, bad timestamps
    Check(check::CheckArgs),
    /// Everything about one frame: sizes, QP, blocks, references, problems
    Frame(frame::FrameArgs),
    /// The syntax of its headers, field by field: SPS, PPS, SEI, slices
    Headers(headers::HeadersArgs),
    /// Its blocks: a list, a map of the QP, or all about one of them
    Blocks(blocks::BlocksArgs),
    /// Its picture as a PNG file, with the QP, the motion and more drawn on it
    Image(image::ImageArgs),
    /// Its frames, or groups of them: size, QP, time and more
    Frames(frames::FramesArgs),
}

fn run(cli: Cli) -> Result<ExitCode, Failure> {
    let (report, has_problems) = match cli.command {
        Command::Info(args) => (info::run(args)?, false),
        Command::Check(args) => check::run(args)?,
        Command::Frame(args) => (frame::run(args)?, false),
        Command::Headers(args) => (headers::run(args)?, false),
        Command::Blocks(args) => (blocks::run(args)?, false),
        Command::Image(args) => (image::run(args)?, false),
        Command::Frames(args) => (frames::run(args)?, false),
    };
    report.print(cli.json)?;
    Ok(ExitCode::from(has_problems as u8))
}

/// Ends the program after wrong arguments. The names that an option takes are
/// in the help, so the help follows when the value of an option is missing.
fn explain(error: clap::Error, mut command: clap::Command) -> ! {
    let is_missing = error.kind() == ErrorKind::InvalidValue
        && matches!(error.get(ContextKind::InvalidValue), Some(ContextValue::String(v)) if v.is_empty());
    if !is_missing {
        error.exit();
    }
    let args: Vec<String> = std::env::args().collect();
    let name = args.iter().find(|a| command.find_subcommand(a).is_some());
    let ask = [Some(&args[0]), name].into_iter().flatten().cloned();
    let help = command.try_get_matches_from_mut(ask.chain(["--help".into()]));
    let help = help.expect_err("help is no match").to_string();
    // As in `--nal --help`.
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{help}");
        std::process::exit(0);
    }
    let message = error.to_string();
    eprint!("{}\n\n{help}", message.lines().next().unwrap_or_default());
    std::process::exit(2);
}

fn main() -> ExitCode {
    let one = |help: &str| format!("{help}\n\n{}", select::ONE_HELP);
    let command = Cli::command().mut_subcommands(|c| match c.get_name() {
        "check" => c.after_help(select::HELP),
        "frames" => c.after_help(frames::columns_help()),
        "frame" => c.after_help(one(frame::HELP)),
        "headers" => c.after_help(one(headers::HELP)),
        "blocks" => c.after_help(one(&blocks::help())),
        "image" => c.after_help(one(&image::help())),
        _ => c,
    });
    let matches = command.clone().try_get_matches();
    let matches = matches.unwrap_or_else(|e| explain(e, command));
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    let level = if cli.verbose { "info" } else { "off" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(level)).init();
    if !cli.verbose {
        streamlens_core::silence_ffmpeg();
    }

    let (code, message) = match run(cli) {
        Ok(code) => return code,
        Err(Failure::Closed) => return ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => (2, message),
        Err(Failure::Read(message)) => (3, message),
    };
    eprintln!("error: {message}");
    ExitCode::from(code)
}
