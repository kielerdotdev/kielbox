//! `ssx import sharex`: bring an existing `ShareX` setup over. One way: the `ShareX` files
//! are only read.

use std::io::{BufRead as _, IsTerminal as _};

use toolkit_services::{
    LayeredSecretStore,
    sharex::{self, Options, SystemDpapi, Target},
};

use crate::{
    app::App,
    cli::{ImportCmd, ImportSharexArgs},
    error::{CliError, CliResult},
    output::{err_line, out_line, out_text},
};

/// Dispatches `ssx import ...`.
pub fn run(app: &App, cmd: ImportCmd) -> CliResult<()> {
    match cmd {
        ImportCmd::Sharex(args) => sharex_import(app, &args),
    }
}

fn sharex_import(app: &App, args: &ImportSharexArgs) -> CliResult<()> {
    let located = sharex::locate(args.path.as_deref())
        .map_err(|e| CliError::new(e).hint("pass the ShareX settings folder with --path"))?;
    let settings = app.load_settings()?;
    let history = if args.no_history || !settings.history.enabled {
        None
    } else {
        Some(app.open_history()?)
    };
    let options = Options {
        take_over_hotkeys: args.take_hotkeys,
        history: !args.no_history,
    };
    let plan = sharex::preview(
        &located,
        &settings,
        &app.paths.config_dir,
        history.as_ref(),
        options,
        &SystemDpapi,
    );
    if args.json {
        out_line(&serde_json::to_string_pretty(&plan.report)?);
    } else {
        out_text(&plan.report.render());
    }
    let blocking = plan.blocking_issues();
    if !blocking.is_empty() {
        return Err(CliError::new(format!(
            "the imported settings would not be valid, so nothing can be applied:\n  {}",
            blocking.join("\n  ")
        )));
    }
    if args.dry_run {
        err_line("dry run: nothing was changed");
        return Ok(());
    }
    if !plan.has_changes() {
        err_line("nothing to import");
        return Ok(());
    }
    if !args.yes {
        if !std::io::stdin().is_terminal() {
            return Err(
                CliError::new("refusing to change settings without confirmation").hint(
                    "review the report, then pass --yes to apply it (or --dry-run to only preview)",
                ),
            );
        }
        err_line(&format!(
            "Apply these changes to {}? The current file is kept as a .bak. [y/N]",
            app.paths.settings_file().display()
        ));
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err(CliError::cancelled());
        }
    }
    let previewed = plan.report.items.len();
    let open_store = LayeredSecretStore::open;
    let report = sharex::apply(
        plan,
        &Target {
            settings_file: app.paths.settings_file(),
            config_dir: app.paths.config_dir.clone(),
            history: history.as_ref(),
            open_store: &open_store,
        },
    )
    .map_err(|e| CliError::new(e.to_string()))?;
    // Problems found while writing (a secret the store refused, ...) are appended.
    for item in &report.items[previewed..] {
        err_line(&format!(
            "{} {}: {}",
            app.err.yellow("warning:"),
            item.subject,
            item.detail
        ));
    }
    out_line(&format!("imported from {}", report.source.display()));
    Ok(())
}
