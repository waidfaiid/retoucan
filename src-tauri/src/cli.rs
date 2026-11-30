//! Command-line mode of the Retoucan app. The Lightroom plugin and MCP
//! clients launch the same binary with a subcommand.

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

use crate::engine::{self, EditOptions};

pub const COMMANDS: &[&str] =
    &["mcp", "edit-selection", "edit", "train", "install-plugin", "styles", "looks", "status", "doctor", "undo", "cleanup", "check", "host"];

/// Returns `None` when the arguments aren't a CLI command (launch the UI).
pub fn run(args: &[String]) -> Option<Result<()>> {
    let cmd = args.get(1)?;
    if !COMMANDS.contains(&cmd.as_str()) {
        return None;
    }
    let r = dispatch(cmd, &args[2..]);
    // LightCraft jobs run in this process: finish them before exiting.
    engine::wait_for_background_jobs();
    if r.is_ok() && matches!(cmd.as_str(), "edit" | "edit-selection" | "undo" | "cleanup" | "check") {
        report_finished_jobs();
    }
    Some(r)
}

/// After waiting for LightCraft jobs, say how they went.
fn report_finished_jobs() {
    let Ok(entries) = std::fs::read_dir(engine::bridge_dir().join("done")) else { return };
    let mut newest: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    newest.sort();
    if let Some(p) = newest.last() {
        let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let s = engine::job_status(id);
        if engine::load_config().host == engine::Host::LightCraft {
            eprintln!("applied {} skipped {} {}", s.applied.unwrap_or(0), s.skipped.unwrap_or(0), s.message.unwrap_or_default());
        }
    }
}

fn host_name() -> &'static str {
    match engine::load_config().host {
        engine::Host::Lightroom => "Lightroom",
        engine::Host::LightCraft => "LightCraft",
    }
}

fn dispatch(cmd: &str, rest: &[String]) -> Result<()> {
    match cmd {
        "mcp" => crate::mcp::serve(),
        "edit-selection" => {
            let lr = engine::lightroom_state();
            if lr.selected.is_empty() {
                bail!("nothing selected in {}", host_name());
            }
            let paths: Vec<PathBuf> = lr.selected.iter().map(PathBuf::from).collect();
            let (job, _) = engine::edit(&paths, &EditOptions::default())?;
            println!("{}", job.id);
            Ok(())
        }
        "edit" => {
            let paths: Vec<PathBuf> = rest.iter().map(PathBuf::from).collect();
            if paths.is_empty() {
                bail!("usage: retoucan edit <photo>...");
            }
            let (job, edits) = engine::edit(&paths, &EditOptions::default())?;
            for e in edits {
                println!("{}  {}", e.path.display(), e.error.unwrap_or_else(|| serde_json::to_string(&e.correction).unwrap()));
            }
            println!("queued job {}", job.id);
            Ok(())
        }
        "train" => {
            let (Some(cat), Some(name)) = (rest.first(), rest.get(1)) else {
                bail!("usage: retoucan train <catalog.lrcat | LightCraft library folder> <style name>");
            };
            let s = engine::train_style(Path::new(cat), name, &|p| eprint!("\r{} {}/{}   ", p.stage, p.done, p.total))?;
            eprintln!();
            println!("{}", serde_json::to_string_pretty(&s)?);
            Ok(())
        }
        "install-plugin" => {
            println!("installed to {}", engine::install_plugin()?.display());
            Ok(())
        }
        "styles" => {
            println!("{}", serde_json::to_string_pretty(&engine::list_styles())?);
            Ok(())
        }
        "looks" => {
            for l in engine::list_looks() {
                println!("{}  [{}] {} ({})", l.uuid, l.group, l.name, l.kind);
            }
            Ok(())
        }
        "undo" | "cleanup" | "check" => {
            let paths: Vec<PathBuf> = rest.iter().map(PathBuf::from).collect();
            if paths.is_empty() {
                bail!("usage: retoucan {cmd} <photo>...");
            }
            println!("queued job {}", engine::queue_action(cmd, &paths)?.id);
            Ok(())
        }
        "host" => {
            // retoucan host lightroom|lightcraft [--port N] [--cli PATH] [--library DIR]
            let mut cfg = engine::load_config();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "lightroom" => cfg.host = engine::Host::Lightroom,
                    "lightcraft" => cfg.host = engine::Host::LightCraft,
                    "--port" => cfg.lightcraft.port = it.next().and_then(|p| p.parse().ok()).ok_or_else(|| anyhow::anyhow!("--port needs a number"))?,
                    "--cli" => cfg.lightcraft.cli = it.next().cloned(),
                    "--library" => cfg.lightcraft.library = it.next().cloned(),
                    _ => bail!("usage: retoucan host lightroom|lightcraft [--port N] [--cli PATH] [--library DIR]"),
                }
            }
            engine::save_config(&cfg)?;
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"host": cfg.host, "lightcraft": cfg.lightcraft}))?);
            Ok(())
        }
        "doctor" => {
            println!("{}", serde_json::to_string_pretty(&engine::doctor())?);
            Ok(())
        }
        "status" => {
            println!("{}", serde_json::to_string_pretty(&engine::lightroom_state())?);
            println!("{}", serde_json::to_string_pretty(&engine::load_config())?);
            Ok(())
        }
        _ => unreachable!(),
    }
}
