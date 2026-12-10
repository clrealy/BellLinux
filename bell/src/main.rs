use bell::apply::{self, Action, Plan, Record, RealRunner, Target};
use std::io::{self, BufRead, Write};
use std::{env, fs, process::ExitCode};

const DEFAULT_CONFIG: &str = "/etc/system.bell";

const USAGE: &str = "\
bell: Bell Linux system tool

usage:
  bell check  [file]           check a .bell file for errors
  bell dump   [file]           print the parsed file as JSON
  bell pkgs   [file]           list packages
  bell plan   [file]           show what `apply` would change
  bell apply  [file] [-y]      make the system match the file
  bell rollback [-y]           switch back to the previous generation
  bell generations             list saved generations

options:
  --root DIR   work on a system mounted at DIR instead of /
               (commands run through `chroot DIR`)
  -y, --yes    don't ask before applying

[file] defaults to /etc/system.bell";

struct Args {
    cmd: String,
    file: Option<String>,
    root: String,
    yes: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut it = env::args().skip(1);
    let mut a = Args { cmd: String::new(), file: None, root: "/".into(), yes: false };
    while let Some(x) = it.next() {
        match x.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "-y" | "--yes" => a.yes = true,
            "--root" => a.root = it.next().ok_or("--root needs a directory")?,
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ if a.cmd.is_empty() => a.cmd = x,
            _ if a.file.is_none() => a.file = Some(x),
            _ => return Err(format!("unexpected argument {x}")),
        }
    }
    if a.cmd.is_empty() {
        return Err(String::new());
    }
    Ok(a)
}

fn read_config(path: &str) -> Result<(String, bell::Config), String> {
    let src = fs::read_to_string(path).map_err(|e| format!("can't read {path}: {e}"))?;
    let cfg = bell::load(&src).map_err(|e| format!("{path}:{e}"))?;
    Ok((src, cfg))
}

fn print_plan(p: &Plan) {
    for w in &p.warnings {
        eprintln!("warning: {w}");
    }
    if p.is_empty() {
        println!("nothing to do, system already matches 🔔");
        return;
    }
    println!("bell will:");
    for a in &p.actions {
        println!("  {a}");
    }
}

fn confirm(yes: bool) -> bool {
    if yes {
        return true;
    }
    print!("apply? [y/N] ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim(), "y" | "Y" | "yes")
}

fn run_plan(cfg: &bell::Config, t: &Target, yes: bool, record: Record) -> Result<(), String> {
    let p = apply::plan(cfg, t).map_err(|e| e.to_string())?;
    print_plan(&p);
    if p.is_empty() {
        // still record the generation / switch so `current` is right
        apply::execute(&p, cfg, t, &mut RealRunner, record, &mut |_| {}).map_err(|e| e.to_string())?;
        return Ok(());
    }
    if !confirm(yes) {
        return Err("cancelled".into());
    }
    let total = p.actions.len();
    let mut done = 0;
    let res = apply::execute(&p, cfg, t, &mut RealRunner, record, &mut |a: &Action| {
        done += 1;
        println!("[{done}/{total}] {a}");
    });
    match res {
        Ok(Some(g)) => {
            println!("done ✅ now on generation {g}");
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(e) => Err(format!(
            "{e}\nstopped partway; finished steps are kept and `bell apply` will pick up where it left off"
        )),
    }
}

fn real_main() -> Result<(), String> {
    let a = parse_args()?;
    let t = Target::new(&a.root);
    let file = a.file.clone().unwrap_or_else(|| DEFAULT_CONFIG.into());

    match a.cmd.as_str() {
        "check" => {
            let (_, cfg) = read_config(&file)?;
            println!("{file}: ok 🔔 ({} blocks, {} pkgs, {} users)", cfg.doc.blocks.len(), cfg.pkgs.len(), cfg.users.len());
            for b in cfg.unknown_keys() {
                eprintln!("note: line {}: `{}` isn't applied by this version of bell", b.line, b.key);
            }
        }
        "dump" => println!("{}", read_config(&file)?.1.doc.to_json()),
        "pkgs" => {
            for p in read_config(&file)?.1.pkgs {
                println!("{}\t{}\t{}", p.name, p.repo, p.build.as_deref().unwrap_or("(default)"));
            }
        }
        "plan" => {
            let (_, cfg) = read_config(&file)?;
            print_plan(&apply::plan(&cfg, &t).map_err(|e| e.to_string())?);
        }
        "apply" => {
            let (src, cfg) = read_config(&file)?;
            run_plan(&cfg, &t, a.yes, Record::NewGeneration(&src))?;
        }
        "rollback" => {
            let n = apply::rollback_target(&t)
                .map_err(|e| e.to_string())?
                .ok_or("no older generation to roll back to")?;
            let path = apply::generation_path(&t, n).display().to_string();
            let (_, cfg) = read_config(&path)?;
            println!("rolling back to generation {n}");
            run_plan(&cfg, &t, a.yes, Record::Switch(n))?;
        }
        "generations" => {
            let cur = apply::current_generation(&t).map_err(|e| e.to_string())?;
            let gens = apply::generations(&t).map_err(|e| e.to_string())?;
            if gens.is_empty() {
                println!("no generations yet, run `bell apply` first");
            }
            for g in gens {
                let mark = if Some(g) == cur { "  <- current" } else { "" };
                println!("{g}{mark}");
            }
        }
        other => return Err(format!("unknown command {other}")),
    }
    Ok(())
}

fn main() -> ExitCode {
    match real_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.is_empty() => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("bell: {e}");
            ExitCode::FAILURE
        }
    }
}
