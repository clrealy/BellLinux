//! `bell apply`: make the system match a `.bell` config.
//!
//! The flow is plan → show → execute:
//!
//! 1. [`plan`] compares the config with what's on disk under `root` and with
//!    bell's own state file, and returns a list of [`Action`]s.
//! 2. The CLI prints the plan and asks before doing anything.
//! 3. [`execute`] runs each action. Package progress is written to the state
//!    file after every step, so a failure halfway leaves an accurate record.
//!
//! Packages are fully declarative: anything bell installed that is no longer
//! in `pkgs` gets removed. Users are only created or changed, never deleted.
//!
//! Every successful apply saves the config as a numbered generation in
//! `/var/lib/bell/generations`, which is what `bell rollback` switches back to.

use crate::{Config, Pkg, User};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const STATE_DIR: &str = "var/lib/bell";
pub const ZONEINFO: &str = "/usr/share/zoneinfo";

/// One change to the system.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    InstallPkg(Pkg),
    RemovePkg(Pkg),
    SetHostname { from: Option<String>, to: String },
    SetTimezone { from: Option<String>, to: String },
    CreateGroup(String),
    CreateUser(User),
    SetShell { user: String, from: String, to: String },
    AddGroups { user: String, groups: Vec<String> },
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let or_none = |o: &Option<String>| o.clone().unwrap_or_else(|| "(unset)".into());
        match self {
            Action::InstallPkg(p) => write!(f, "+ install  {p}"),
            Action::RemovePkg(p) => write!(f, "- remove   {p}"),
            Action::SetHostname { from, to } => write!(f, "~ hostname {} -> {to}", or_none(from)),
            Action::SetTimezone { from, to } => write!(f, "~ timezone {} -> {to}", or_none(from)),
            Action::CreateGroup(g) => write!(f, "+ group    {g}"),
            Action::CreateUser(u) => {
                write!(f, "+ user     {}", u.name)?;
                if let Some(s) = &u.shell {
                    write!(f, " (shell {})", shell_path(s))?;
                }
                if !u.groups.is_empty() {
                    write!(f, " (groups {})", u.groups.join(","))?;
                }
                Ok(())
            }
            Action::SetShell { user, from, to } => write!(f, "~ shell    {user}: {from} -> {to}"),
            Action::AddGroups { user, groups } => write!(f, "+ groups   {user}: {}", groups.join(",")),
        }
    }
}

#[derive(Debug, Default)]
pub struct Plan {
    pub actions: Vec<Action>,
    pub warnings: Vec<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

#[derive(Debug)]
pub enum ApplyError {
    Io(PathBuf, io::Error),
    Command { argv: Vec<String>, msg: String },
    Config(String),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyError::Io(p, e) => write!(f, "{}: {e}", p.display()),
            ApplyError::Command { argv, msg } => write!(f, "`{}` failed: {msg}", argv.join(" ")),
            ApplyError::Config(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for ApplyError {}

type Result<T> = std::result::Result<T, ApplyError>;

fn io_err(p: &Path) -> impl FnOnce(io::Error) -> ApplyError + '_ {
    move |e| ApplyError::Io(p.to_path_buf(), e)
}

/// Runs external commands. Swapped for a fake in tests.
pub trait Runner {
    fn run(&mut self, argv: &[String]) -> std::result::Result<(), String>;
}

/// Runs commands for real, output going straight to the terminal.
pub struct RealRunner;

impl Runner for RealRunner {
    fn run(&mut self, argv: &[String]) -> std::result::Result<(), String> {
        let status = Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("exited with {status}"))
        }
    }
}

/// Where the system being configured lives. `/` for the running system, or a
/// directory (an install target, an ISO rootfs) that commands run in via chroot.
pub struct Target {
    pub root: PathBuf,
}

impl Target {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Target { root: root.into() }
    }

    /// `/etc/hostname` → `<root>/etc/hostname`
    pub fn path(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }

    fn is_live(&self) -> bool {
        self.root == Path::new("/")
    }

    /// Prefix a command with `chroot <root>` when not targeting `/`.
    fn cmd(&self, args: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        if !self.is_live() {
            v.push("chroot".into());
            v.push(self.root.display().to_string());
        }
        v.extend(args.iter().map(|s| s.to_string()));
        v
    }

    fn state_file(&self) -> PathBuf {
        self.path(STATE_DIR).join("state.bell")
    }

    fn gen_dir(&self) -> PathBuf {
        self.path(STATE_DIR).join("generations")
    }

    fn current_file(&self) -> PathBuf {
        self.path(STATE_DIR).join("current")
    }
}

/// Turn `tstshell` into `/usr/bin/tstshell`; absolute paths pass through.
pub fn shell_path(s: &str) -> String {
    if s.starts_with('/') {
        s.to_string()
    } else {
        format!("/usr/bin/{s}")
    }
}

// ---------- reading the current system ----------

fn read_opt(p: &Path) -> Result<Option<String>> {
    match fs::read_to_string(p) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ApplyError::Io(p.to_path_buf(), e)),
    }
}

/// Packages bell itself has installed (from `state.bell`).
pub fn installed_pkgs(t: &Target) -> Result<Vec<Pkg>> {
    let p = t.state_file();
    match read_opt(&p)? {
        None => Ok(vec![]),
        Some(src) => crate::load(&src)
            .map(|c| c.pkgs)
            .map_err(|e| ApplyError::Config(format!("{}: {e}", p.display()))),
    }
}

fn current_hostname(t: &Target) -> Result<Option<String>> {
    Ok(read_opt(&t.path("/etc/hostname"))?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

fn current_timezone(t: &Target) -> Option<String> {
    let link = fs::read_link(t.path("/etc/localtime")).ok()?;
    let s = link.to_string_lossy().into_owned();
    s.find("zoneinfo/").map(|i| s[i + "zoneinfo/".len()..].to_string())
}

/// name → login shell, from `/etc/passwd`.
fn current_users(t: &Target) -> Result<BTreeMap<String, String>> {
    let mut m = BTreeMap::new();
    if let Some(s) = read_opt(&t.path("/etc/passwd"))? {
        for line in s.lines() {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() >= 7 {
                m.insert(f[0].to_string(), f[6].to_string());
            }
        }
    }
    Ok(m)
}

/// group → members, from `/etc/group`.
fn current_groups(t: &Target) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut m = BTreeMap::new();
    if let Some(s) = read_opt(&t.path("/etc/group"))? {
        for line in s.lines() {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() >= 4 {
                let members = f[3].split(',').filter(|x| !x.is_empty()).map(String::from).collect();
                m.insert(f[0].to_string(), members);
            }
        }
    }
    Ok(m)
}

// ---------- planning ----------

/// Work out what has to change for `t` to match `cfg`.
pub fn plan(cfg: &Config, t: &Target) -> Result<Plan> {
    let mut plan = Plan::default();

    for b in cfg.unknown_keys() {
        plan.warnings.push(format!("line {}: `{}` isn't something bell can apply yet, skipping", b.line, b.key));
    }

    // packages: install what's new or changed (same name, different repo/build)
    let installed = installed_pkgs(t)?;
    for p in &cfg.pkgs {
        if p.repo != "gurt" {
            return Err(ApplyError::Config(format!(
                "package `{p}`: only the `gurt` repo is supported right now"
            )));
        }
        if !installed.contains(p) {
            plan.actions.push(Action::InstallPkg(p.clone()));
        }
    }

    if let Some(h) = &cfg.hostname {
        let cur = current_hostname(t)?;
        if cur.as_deref() != Some(h) {
            plan.actions.push(Action::SetHostname { from: cur, to: h.clone() });
        }
    }

    if let Some(tz) = &cfg.timezone {
        let cur = current_timezone(t);
        if cur.as_deref() != Some(tz) {
            plan.actions.push(Action::SetTimezone { from: cur, to: tz.clone() });
        }
    }

    // users and the groups they need
    let users = current_users(t)?;
    let groups = current_groups(t)?;
    let mut new_groups = BTreeSet::new();
    for u in &cfg.users {
        for g in &u.groups {
            if !groups.contains_key(g) && new_groups.insert(g.clone()) {
                plan.actions.push(Action::CreateGroup(g.clone()));
            }
        }
        match users.get(&u.name) {
            None => plan.actions.push(Action::CreateUser(u.clone())),
            Some(cur_shell) => {
                if let Some(s) = &u.shell {
                    let want = shell_path(s);
                    if &want != cur_shell {
                        plan.actions.push(Action::SetShell {
                            user: u.name.clone(),
                            from: cur_shell.clone(),
                            to: want,
                        });
                    }
                }
                let missing: Vec<String> = u
                    .groups
                    .iter()
                    .filter(|g| !groups.get(*g).is_some_and(|m| m.contains(&u.name)))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    plan.actions.push(Action::AddGroups { user: u.name.clone(), groups: missing });
                }
            }
        }
    }
    let wanted: BTreeSet<&str> = cfg.users.iter().map(|u| u.name.as_str()).collect();
    for b in installed_users_note(t, &wanted)? {
        plan.warnings.push(b);
    }

    // removals go last, so a failed install never leaves you with less than before
    for p in &installed {
        if !cfg.pkgs.iter().any(|q| q.name == p.name) {
            plan.actions.push(Action::RemovePkg(p.clone()));
        }
    }

    Ok(plan)
}

/// Users bell created before that are gone from the config. Bell never deletes
/// users (that'd nuke a home dir), it just says so.
fn installed_users_note(t: &Target, wanted: &BTreeSet<&str>) -> Result<Vec<String>> {
    let p = t.path(STATE_DIR).join("users");
    let Some(s) = read_opt(&p)? else { return Ok(vec![]) };
    Ok(s.lines()
        .filter(|n| !n.is_empty() && !wanted.contains(n))
        .map(|n| format!("user `{n}` was removed from the config; bell doesn't delete users, run `userdel {n}` yourself if you mean it"))
        .collect())
}

// ---------- executing ----------

fn write_atomic(p: &Path, data: &[u8]) -> Result<()> {
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir).map_err(io_err(dir))?;
    }
    let tmp = p.with_extension("bell-tmp");
    fs::write(&tmp, data).map_err(io_err(&tmp))?;
    fs::rename(&tmp, p).map_err(io_err(p))
}

fn symlink_atomic(target: &str, link: &Path) -> Result<()> {
    if let Some(dir) = link.parent() {
        fs::create_dir_all(dir).map_err(io_err(dir))?;
    }
    let tmp = link.with_extension("bell-tmp");
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp).map_err(io_err(&tmp))?;
    fs::rename(&tmp, link).map_err(io_err(link))
}

fn write_state(t: &Target, pkgs: &[Pkg]) -> Result<()> {
    let mut s = String::from("# written by `bell apply`, don't edit by hand\npkgs /\n");
    for p in pkgs {
        s.push_str(&format!("  {p}\n"));
    }
    s.push_str("/\n");
    write_atomic(&t.state_file(), s.as_bytes())
}

fn install_cmd(t: &Target, p: &Pkg) -> Vec<String> {
    let mut a = vec!["gurt", "install", p.name.as_str()];
    if let Some(b) = &p.build {
        a.extend(["--source", b.as_str()]);
    }
    t.cmd(&a)
}

fn remove_cmd(t: &Target, p: &Pkg) -> Vec<String> {
    t.cmd(&["gurt", "remove", p.name.as_str()])
}

fn run(r: &mut dyn Runner, argv: Vec<String>) -> Result<()> {
    r.run(&argv).map_err(|msg| ApplyError::Command { argv, msg })
}

/// What to record once the actions succeed.
pub enum Record<'a> {
    /// A fresh apply: save `src` as a new generation (skipped if unchanged).
    NewGeneration(&'a str),
    /// A rollback: just point `current` at this generation.
    Switch(u32),
}

/// Run `plan` against `t`. `log` gets a line per finished action.
pub fn execute(
    plan: &Plan,
    cfg: &Config,
    t: &Target,
    r: &mut dyn Runner,
    record: Record,
    log: &mut dyn FnMut(&Action),
) -> Result<Option<u32>> {
    let mut state = installed_pkgs(t)?;

    for a in &plan.actions {
        match a {
            Action::InstallPkg(p) => {
                run(r, install_cmd(t, p))?;
                state.retain(|q| q.name != p.name);
                state.push(p.clone());
                write_state(t, &state)?;
            }
            Action::RemovePkg(p) => {
                run(r, remove_cmd(t, p))?;
                state.retain(|q| q.name != p.name);
                write_state(t, &state)?;
            }
            Action::SetHostname { to, .. } => {
                write_atomic(&t.path("/etc/hostname"), format!("{to}\n").as_bytes())?;
                if t.is_live() {
                    // best effort: change the running hostname too
                    let _ = r.run(&["hostname".into(), to.clone()]);
                }
            }
            Action::SetTimezone { to, .. } => {
                let zone = format!("{ZONEINFO}/{to}");
                if !t.path(&zone).is_file() {
                    return Err(ApplyError::Config(format!(
                        "timezone `{to}`: {zone} doesn't exist (is tzdata in pkgs?)"
                    )));
                }
                symlink_atomic(&zone, &t.path("/etc/localtime"))?;
                write_atomic(&t.path("/etc/timezone"), format!("{to}\n").as_bytes())?;
            }
            Action::CreateGroup(g) => run(r, t.cmd(&["groupadd", g]))?,
            Action::CreateUser(u) => {
                let shell = u.shell.as_deref().map(shell_path);
                let groups = u.groups.join(",");
                let mut a = vec!["useradd", "-m"];
                if let Some(s) = &shell {
                    a.extend(["-s", s.as_str()]);
                }
                if !groups.is_empty() {
                    a.extend(["-G", groups.as_str()]);
                }
                a.push(&u.name);
                run(r, t.cmd(&a))?;
            }
            Action::SetShell { user, to, .. } => run(r, t.cmd(&["usermod", "-s", to, user]))?,
            Action::AddGroups { user, groups } => {
                run(r, t.cmd(&["usermod", "-aG", &groups.join(","), user]))?
            }
        }
        log(a);
    }

    // remember which users bell manages, for the "removed from config" warning
    let names: String = cfg.users.iter().map(|u| format!("{}\n", u.name)).collect();
    write_atomic(&t.path(STATE_DIR).join("users"), names.as_bytes())?;

    match record {
        Record::NewGeneration(src) => save_generation(t, src),
        Record::Switch(n) => {
            write_atomic(&t.current_file(), format!("{n}\n").as_bytes())?;
            Ok(Some(n))
        }
    }
}

// ---------- generations ----------

/// All saved generation numbers, oldest first.
pub fn generations(t: &Target) -> Result<Vec<u32>> {
    let dir = t.gen_dir();
    let mut v = Vec::new();
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(v),
        Err(e) => return Err(ApplyError::Io(dir, e)),
    };
    for e in rd {
        let e = e.map_err(io_err(&dir))?;
        if let Some(n) = e.file_name().to_str().and_then(|s| s.strip_suffix(".bell")).and_then(|s| s.parse().ok()) {
            v.push(n);
        }
    }
    v.sort_unstable();
    Ok(v)
}

pub fn current_generation(t: &Target) -> Result<Option<u32>> {
    Ok(read_opt(&t.current_file())?.and_then(|s| s.trim().parse().ok()))
}

pub fn generation_path(t: &Target, n: u32) -> PathBuf {
    t.gen_dir().join(format!("{n}.bell"))
}

fn save_generation(t: &Target, src: &str) -> Result<Option<u32>> {
    if let Some(cur) = current_generation(t)? {
        if read_opt(&generation_path(t, cur))?.as_deref() == Some(src) {
            return Ok(Some(cur)); // nothing changed, no new generation
        }
    }
    let n = generations(t)?.last().copied().unwrap_or(0) + 1;
    write_atomic(&generation_path(t, n), src.as_bytes())?;
    write_atomic(&t.current_file(), format!("{n}\n").as_bytes())?;
    Ok(Some(n))
}

/// The generation `bell rollback` would switch to: the newest one older than current.
pub fn rollback_target(t: &Target) -> Result<Option<u32>> {
    let Some(cur) = current_generation(t)? else { return Ok(None) };
    Ok(generations(t)?.into_iter().rfind(|&n| n < cur))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load;

    struct Fake {
        log: Vec<String>,
        fail_on: Option<&'static str>,
    }

    impl Runner for Fake {
        fn run(&mut self, argv: &[String]) -> std::result::Result<(), String> {
            let line = argv.join(" ");
            if self.fail_on.is_some_and(|f| line.contains(f)) {
                return Err("boom".into());
            }
            self.log.push(line);
            Ok(())
        }
    }

    fn fake() -> Fake {
        Fake { log: vec![], fail_on: None }
    }

    fn tmp_root(name: &str) -> Target {
        let d = std::env::temp_dir().join(format!("bell-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("etc")).unwrap();
        fs::write(d.join("etc/passwd"), "root:x:0:0:root:/root:/bin/bash\n").unwrap();
        fs::write(d.join("etc/group"), "root:x:0:\nvideo:x:44:\n").unwrap();
        fs::create_dir_all(d.join("usr/share/zoneinfo/America")).unwrap();
        fs::write(d.join("usr/share/zoneinfo/America/New_York"), "TZif").unwrap();
        fs::write(d.join("usr/share/zoneinfo/UTC"), "TZif").unwrap();
        Target::new(d)
    }

    fn apply(t: &Target, src: &str, r: &mut Fake) -> (Plan, Option<u32>) {
        let cfg = load(src).unwrap();
        let p = plan(&cfg, t).unwrap();
        let g = execute(&p, &cfg, t, r, Record::NewGeneration(src), &mut |_| {}).unwrap();
        (p, g)
    }

    const V1: &str = "\
hostname / pompompurin /
timezone / America/New_York /
user /
  name / clearly124 /
  shell / tstshell /
  groups /
    wheel
    video
  /
/
pkgs /
  firefox:gurt;pacman
  htop
/
";

    #[test]
    fn fresh_apply() {
        let t = tmp_root("fresh");
        let mut r = fake();
        let (p, g) = apply(&t, V1, &mut r);
        assert_eq!(g, Some(1));
        assert_eq!(p.actions.len(), 6, "{:#?}", p.actions);

        let root = t.root.display().to_string();
        assert_eq!(r.log[0], format!("chroot {root} gurt install firefox --source pacman"));
        assert_eq!(r.log[1], format!("chroot {root} gurt install htop"));
        assert!(r.log.contains(&format!("chroot {root} groupadd wheel")));
        assert!(!r.log.iter().any(|l| l.contains("groupadd video")));
        assert!(r.log.contains(&format!(
            "chroot {root} useradd -m -s /usr/bin/tstshell -G wheel,video clearly124"
        )));

        assert_eq!(fs::read_to_string(t.path("/etc/hostname")).unwrap(), "pompompurin\n");
        assert_eq!(
            fs::read_link(t.path("/etc/localtime")).unwrap(),
            Path::new("/usr/share/zoneinfo/America/New_York")
        );
        assert_eq!(installed_pkgs(&t).unwrap().len(), 2);
        assert_eq!(fs::read_to_string(generation_path(&t, 1)).unwrap(), V1);
    }

    #[test]
    fn second_apply_is_a_noop_then_removes() {
        let t = tmp_root("noop");
        apply(&t, V1, &mut fake());
        // pretend useradd/groupadd really ran
        fs::write(t.path("/etc/passwd"), "clearly124:x:1000:1000::/home/clearly124:/usr/bin/tstshell\n").unwrap();
        fs::write(t.path("/etc/group"), "wheel:x:10:clearly124\nvideo:x:44:clearly124\n").unwrap();

        let cfg = load(V1).unwrap();
        assert!(plan(&cfg, &t).unwrap().is_empty());

        let v2 = V1.replace("  htop\n", "").replace("tstshell", "/bin/bash");
        let mut r = fake();
        let (p, g) = apply(&t, &v2, &mut r);
        assert_eq!(g, Some(2));
        assert_eq!(p.actions.len(), 2, "{:#?}", p.actions);
        assert!(r.log.iter().any(|l| l.ends_with("usermod -s /bin/bash clearly124")));
        assert!(r.log.last().unwrap().ends_with("gurt remove htop"));
        assert_eq!(installed_pkgs(&t).unwrap().len(), 1);
    }

    #[test]
    fn same_config_doesnt_make_new_generation() {
        let t = tmp_root("samegen");
        apply(&t, V1, &mut fake());
        let (_, g) = apply(&t, V1, &mut fake());
        assert_eq!(g, Some(1));
        assert_eq!(generations(&t).unwrap(), vec![1]);
    }

    #[test]
    fn build_change_reinstalls() {
        let t = tmp_root("rebuild");
        apply(&t, "pkgs /\n  firefox\n/\n", &mut fake());
        let cfg = load("pkgs /\n  firefox:gurt;pacman\n/\n").unwrap();
        let p = plan(&cfg, &t).unwrap();
        assert_eq!(p.actions.len(), 1);
        assert!(matches!(&p.actions[0], Action::InstallPkg(x) if x.build.as_deref() == Some("pacman")));
    }

    #[test]
    fn failure_keeps_partial_state() {
        let t = tmp_root("fail");
        let cfg = load(V1).unwrap();
        let p = plan(&cfg, &t).unwrap();
        let mut r = Fake { log: vec![], fail_on: Some("install htop") };
        let e = execute(&p, &cfg, &t, &mut r, Record::NewGeneration(V1), &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("gurt install htop"));
        let got = installed_pkgs(&t).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "firefox");
        assert!(generations(&t).unwrap().is_empty());
    }

    #[test]
    fn rollback() {
        let t = tmp_root("rollback");
        apply(&t, V1, &mut fake());
        let v2 = V1.replace("timezone / America/New_York /", "timezone / UTC /");
        apply(&t, &v2, &mut fake());
        assert_eq!(rollback_target(&t).unwrap(), Some(1));

        let old = fs::read_to_string(generation_path(&t, 1)).unwrap();
        let cfg = load(&old).unwrap();
        let p = plan(&cfg, &t).unwrap();
        assert!(p.actions.iter().any(|a| matches!(a, Action::SetTimezone { to, .. } if to == "America/New_York")));
        execute(&p, &cfg, &t, &mut fake(), Record::Switch(1), &mut |_| {}).unwrap();
        assert_eq!(current_generation(&t).unwrap(), Some(1));
        assert_eq!(generations(&t).unwrap(), vec![1, 2]);
        assert_eq!(rollback_target(&t).unwrap(), None);
    }

    #[test]
    fn missing_timezone_errors() {
        let t = tmp_root("badtz");
        let src = "timezone / Mars/Olympus_Mons /";
        let cfg = load(src).unwrap();
        let p = plan(&cfg, &t).unwrap();
        let e = execute(&p, &cfg, &t, &mut fake(), Record::NewGeneration(src), &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("tzdata"));
    }

    #[test]
    fn unknown_keys_warn() {
        let t = tmp_root("unknown");
        let p = plan(&load("desktop / kde /").unwrap(), &t).unwrap();
        assert!(p.is_empty());
        assert!(p.warnings[0].contains("desktop"));
    }

    #[test]
    fn non_gurt_repo_rejected() {
        let t = tmp_root("repo");
        assert!(plan(&load("pkgs /\n  firefox:flathub\n/").unwrap(), &t).is_err());
    }
}
