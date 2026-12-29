//! pf: Pocketful from the terminal.
//!
//! stdout carries data (tables, JSON, CSV); notices, hints, warnings and prompts go to stderr.
//! Exit codes: 0 ok, 1 failure, 2 usage / validation, 130 cancelled.

mod alerts;
mod app;
mod cache;
mod cli;
mod cmd_account;
mod cmd_auth;
mod cmd_market;
mod cmd_trade;
mod config;
mod error;
mod feed;
mod http;
mod instruments;
mod ipo;
mod out;
mod planner;
mod qr;
mod tui;
mod util;
mod wire;

use clap::{CommandFactory, Parser};
use cli::{Cli, Cmd};
use error::{Error, Result};
use serde_json::json;

/// Commands that change account state (refused up front on read-only profiles).
fn is_write(cmd: &Cmd) -> bool {
    use cli::{GttCmd, WatchlistCmd};
    match cmd {
        Cmd::Buy(_) | Cmd::Sell(_) | Cmd::Modify(_) | Cmd::Cancel(_) | Cmd::Exit(_) | Cmd::Convert(_) => true,
        Cmd::Gtt(g) => !matches!(g, GttCmd::List),
        Cmd::Watchlist(w) => !matches!(w, WatchlistCmd::List | WatchlistCmd::Show { .. }),
        _ => false,
    }
}

fn run(cli: Cli) -> Result<()> {
    let cmd = match cli.cmd {
        Some(Cmd::Tui) => return tui::run(cli.g),
        Some(c) => c,
        None => {
            let tty = std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::io::IsTerminal::is_terminal(&std::io::stdin());
            if tty && !cli.g.json {
                return tui::run(cli.g);
            }
            let _ = Cli::command().print_help();
            return Err(Error::usage("No command given (run `pf tui` for the full-screen terminal)"));
        }
    };
    let mut app = app::App::new(cli.g)?;
    if is_write(&cmd) && !app.g.dry_run && app.read_only() {
        return Err(Error::hinted(
            "ReadOnly",
            format!("Profile '{}' is read-only: nothing was sent", app.profile),
            format!("pf profile set {} --read-only false (or unset POCKETFUL_READONLY)", app.profile),
        ));
    }
    let r = dispatch(&mut app, cmd);
    app.finish();
    r
}

fn dispatch(app: &mut app::App, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Login(a) => cmd_auth::login(app, a),
        Cmd::Logout => cmd_auth::logout(app),
        Cmd::Whoami => cmd_auth::whoami(app),
        Cmd::Profile(c) => cmd_auth::profile(app, c),
        Cmd::Config(c) => cmd_auth::config_cmd(app, c),
        Cmd::Doctor => cmd_auth::doctor(app),
        Cmd::Funds => cmd_account::funds(app),
        Cmd::Holdings(a) => cmd_account::holdings(app, a),
        Cmd::Positions(a) => cmd_account::positions(app, a),
        Cmd::Summary => cmd_account::summary(app),
        Cmd::Orders(a) => cmd_account::orders(app, a),
        Cmd::Order { id } => cmd_account::order(app, &id),
        Cmd::Trades => cmd_account::trades(app),
        Cmd::Buy(a) => cmd_trade::place(app, a, 1),
        Cmd::Sell(a) => cmd_trade::place(app, a, -1),
        Cmd::Margin(a) => cmd_trade::margin(app, a),
        Cmd::Modify(a) => cmd_trade::modify(app, a),
        Cmd::Cancel(a) => cmd_trade::cancel(app, a),
        Cmd::Exit(a) => cmd_trade::exit(app, a),
        Cmd::Convert(a) => cmd_trade::convert(app, a),
        Cmd::Gtt(c) => cmd_trade::gtt(app, c),
        Cmd::Alerts => alerts::show(app),
        Cmd::Ipo(a) => ipo::command(app, a),
        Cmd::Search(a) => cmd_market::search(app, a),
        Cmd::Instrument { symbol } => cmd_market::instrument(app, &symbol),
        Cmd::Ltp { symbols } => cmd_market::ltp(app, &symbols),
        Cmd::Quote { symbols } => cmd_market::quote(app, &symbols),
        Cmd::Depth { symbol } => cmd_market::depth(app, &symbol),
        Cmd::History(a) => cmd_market::history(app, a),
        Cmd::Chain(a) => cmd_market::chain(app, a),
        Cmd::Market => cmd_market::market(app),
        Cmd::Watch(a) => cmd_market::watch(app, a),
        Cmd::Stream(c) => cmd_market::stream(app, c),
        Cmd::Watchlist(c) => cmd_market::watchlist(app, c),
        Cmd::Api(a) => cmd_auth::api(app, a),
        Cmd::Tui => Err(Error::usage("pf tui runs on its own")),
        Cmd::Completion { shell } => {
            let mut buf = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "pf", &mut buf);
            let _ = std::io::Write::write_all(&mut std::io::stdout(), &buf);
            Ok(())
        }
    }
}

fn report(e: &Error, json_mode: bool) {
    if json_mode {
        let mut err = json!({"type": e.kind(), "message": e.to_string()});
        if let Some(c) = e.code() {
            err["code"] = json!(c);
        }
        if let Some(h) = e.hint() {
            err["hint"] = json!(h);
        }
        if let Error::Api { status, body: Some(b), .. } = e {
            err["status"] = json!(status);
            err["response"] = b.clone();
        }
        let mut v = json!({"ok": false, "error": err});
        if e.kind() == "OutcomeUnknown" {
            v["outcome"] = json!("unknown");
        }
        let _ = std::io::Write::write_all(&mut std::io::stdout(), format!("{v}\n").as_bytes());
        return;
    }
    let color = std::io::IsTerminal::is_terminal(&std::io::stderr()) && std::env::var_os("NO_COLOR").is_none();
    let (r, d, x) = if color { ("\x1b[31m", "\x1b[2m", "\x1b[0m") } else { ("", "", "") };
    if !matches!(e, Error::Cancelled) {
        eprintln!("{r}error:{x} {e}");
    } else {
        eprintln!("{d}cancelled: nothing was sent{x}");
    }
    if let Some(h) = e.hint() {
        eprintln!("{d}hint: {h}{x}");
    }
}

fn main() {
    http::tls_provider_init();
    let cli = Cli::parse();
    let json_mode = cli.g.json;
    if let Err(e) = run(cli) {
        report(&e, json_mode);
        std::process::exit(e.exit_code());
    }
}
