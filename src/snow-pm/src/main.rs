use alpm::{Alpm, SigLevel};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

#[derive(Parser)]
#[command(
    name = "snow",
    version,
    about = "BlizzOS unified libalpm + AUR package manager",
    after_help = "Examples:\n  snow get kitty wvkbd                 Install from repos and/or AUR\n  snow get --needed --no-confirm git   Skip up-to-date packages & prompts\n  snow get ./pkg.pkg.tar.zst           Install a local package file (pacman -U)\n  snow local ./pkg.pkg.tar.zst         Explicitly install local package files\n  snow sync -y                         Full system + AUR upgrade\n  snow search browser                  Search all repos and AUR\n  snow drop wvkbd                      Remove package and unused deps\n  snow clean                           Remove orphans and clear caches\n  snow help get                        Show detailed help for a command"
)]
struct Cli {
    /// Skip confirmation prompts (also accepts --no-confirm and -y)
    #[arg(long, alias = "no-confirm", short = 'y', global = true)]
    noconfirm: bool,

    /// Skip reinstalling up-to-date packages
    #[arg(long, global = true)]
    needed: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Search repos ([blizzos], [sheng], Arch ARM) and AUR together
    #[command(visible_alias = "s")]
    Search {
        query: String,
        /// Search official/custom repos only
        #[arg(long)]
        repo: bool,
        /// Search AUR only
        #[arg(long)]
        aur: bool,
    },
    /// Show package details from local DB, sync repos, or AUR
    Info { pkg: String },
    /// List installed packages
    #[command(visible_alias = "ls")]
    List {
        /// Show only foreign / AUR packages
        #[arg(long, short = 'm')]
        aur: bool,
    },
    /// Install packages from repos, AUR, or local .pkg.tar.* files
    #[command(visible_aliases = ["install", "i"])]
    Get {
        #[arg(required = true)]
        pkgs: Vec<String>,
        /// Force reinstall/rebuild even if up to date
        #[arg(long)]
        rebuild: bool,
    },
    /// Install local or URL package archives (pacman -U)
    #[command(visible_aliases = ["pkg", "file"])]
    Local {
        #[arg(required = true)]
        files: Vec<String>,
    },
    /// Remove packages and unused dependencies
    #[command(visible_aliases = ["remove", "rm"])]
    Drop {
        #[arg(required = true)]
        pkgs: Vec<String>,
    },
    /// Full system upgrade (repos + AUR)
    #[command(visible_aliases = ["update", "upgrade", "u"])]
    Sync {
        /// Upgrade repository packages only
        #[arg(long)]
        repo: bool,
        /// Upgrade AUR packages only
        #[arg(long)]
        aur: bool,
    },
    /// Remove orphan packages and clean pacman + AUR build caches
    Clean,
    /// Legacy alias: search the AUR only
    #[command(hide = true)]
    AurSearch { query: String },
    /// Legacy alias: install an AUR package
    #[command(hide = true)]
    AurGet { pkg: String },
}

#[derive(Deserialize)]
struct AurResponse {
    results: Vec<AurPkg>,
}

#[derive(Deserialize, Clone)]
struct AurPkg {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "PackageBase")]
    package_base: String,
    #[serde(rename = "Version")]
    version: String,
    #[serde(rename = "Description")]
    description: Option<String>,
    #[serde(rename = "URL")]
    url: Option<String>,
    #[serde(rename = "Maintainer")]
    maintainer: Option<String>,
    #[serde(rename = "NumVotes")]
    num_votes: Option<u64>,
    #[serde(rename = "Depends", default)]
    depends: Vec<String>,
    #[serde(rename = "MakeDepends", default)]
    make_depends: Vec<String>,
    #[serde(rename = "CheckDepends", default)]
    check_depends: Vec<String>,
}

fn init_alpm() -> Result<Alpm, Box<dyn std::error::Error>> {
    let conf = pacmanconf::Config::from_file("/etc/pacman.conf")?;
    let mut handle = Alpm::new(conf.root_dir, conf.db_path)?;
    for repo in conf.repos {
        handle.register_syncdb(repo.name, SigLevel::USE_DEFAULT)?;
    }
    Ok(handle)
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}

fn run_pacman(args: &[&str]) -> bool {
    let status = if is_root() {
        Command::new("pacman").args(args).status()
    } else {
        let mut full = vec!["pacman"];
        full.extend_from_slice(args);
        Command::new("sudo").args(&full).status()
    };
    matches!(status, Ok(s) if s.success())
}

fn is_pkg_archive(target: &str) -> bool {
    [
        ".pkg.tar.zst",
        ".pkg.tar.xz",
        ".pkg.tar.gz",
        ".pkg.tar.bz2",
        ".pkg.tar",
    ]
    .iter()
    .any(|ext| target.ends_with(ext))
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn strip_dep_ver(dep: &str) -> &str {
    dep.split(['>', '<', '=']).next().unwrap_or(dep)
}

fn is_satisfied_locally(dep: &str) -> bool {
    Command::new("pacman")
        .args(["-T", dep])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn in_sync_repo(handle: &Alpm, dep: &str) -> bool {
    let base = strip_dep_ver(dep);
    for db in handle.syncdbs() {
        if db.pkg(base).is_ok() {
            return true;
        }
    }
    Command::new("pacman")
        .args(["-Sp", "--noconfirm", base])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn vercmp_lt(local: &str, remote: &str) -> bool {
    match Command::new("vercmp").args([local, remote]).output() {
        Ok(o) if o.status.success() => {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<i32>()
                .unwrap_or(0)
                < 0
        }
        _ => false,
    }
}

fn confirm(prompt: &str) -> bool {
    print!("{prompt} [Y/n] ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    let ans = input.trim().to_lowercase();
    ans.is_empty() || ans == "y" || ans == "yes"
}

fn aur_cache_root() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".cache/snow/aur")
}

fn aur_info_batch(names: &[String]) -> Result<HashMap<String, AurPkg>, String> {
    let mut map = HashMap::new();
    for chunk in names.chunks(50) {
        let mut url = String::from("https://aur.archlinux.org/rpc/v5/info?");
        for (i, name) in chunk.iter().enumerate() {
            if i > 0 {
                url.push('&');
            }
            url.push_str("arg[]=");
            url.push_str(&url_encode(name));
        }
        let resp: AurResponse = ureq::get(&url)
            .call()
            .map_err(|e| e.to_string())?
            .into_json()
            .map_err(|e| e.to_string())?;
        for pkg in resp.results {
            map.insert(pkg.name.clone(), pkg);
        }
    }
    Ok(map)
}

fn aur_search(query: &str) -> Result<Vec<AurPkg>, String> {
    let url = format!(
        "https://aur.archlinux.org/rpc/v5/search/{}",
        url_encode(query)
    );
    let resp: AurResponse = ureq::get(&url)
        .call()
        .map_err(|e| e.to_string())?
        .into_json()
        .map_err(|e| e.to_string())?;
    Ok(resp.results)
}

fn get_foreign_pkgs(handle: &Alpm) -> Vec<(String, String)> {
    let mut sync_names = HashSet::new();
    for db in handle.syncdbs() {
        for pkg in db.pkgs() {
            sync_names.insert(pkg.name().to_string());
        }
    }
    let mut foreign = Vec::new();
    for pkg in handle.localdb().pkgs() {
        if !sync_names.contains(pkg.name()) {
            foreign.push((pkg.name().to_string(), pkg.version().to_string()));
        }
    }
    foreign
}

fn resolve_aur_recursive(
    name: &str,
    handle: &Alpm,
    cache: &mut HashMap<String, AurPkg>,
    visiting: &mut HashSet<String>,
    visited: &mut HashSet<String>,
    seen_bases: &mut HashSet<String>,
    order: &mut Vec<AurPkg>,
) -> Result<(), String> {
    if visited.contains(name) || !visiting.insert(name.to_string()) {
        return Ok(());
    }

    if !cache.contains_key(name) {
        let fetched = aur_info_batch(&[name.to_string()])?;
        cache.extend(fetched);
    }

    let info = cache
        .get(name)
        .cloned()
        .ok_or_else(|| format!("package '{name}' not found in repos or AUR"))?;

    for raw_dep in info
        .depends
        .iter()
        .chain(&info.make_depends)
        .chain(&info.check_depends)
    {
        if is_satisfied_locally(raw_dep) || in_sync_repo(handle, raw_dep) {
            continue;
        }
        let dep_name = strip_dep_ver(raw_dep);
        resolve_aur_recursive(dep_name, handle, cache, visiting, visited, seen_bases, order)?;
    }

    visiting.remove(name);
    visited.insert(name.to_string());
    if seen_bases.insert(info.package_base.clone()) {
        order.push(info);
    }
    Ok(())
}

fn build_aur_list(targets: &[String], handle: &Alpm, noconfirm: bool, needed: bool) -> bool {
    if is_root() {
        eprintln!("snow: refusing to build AUR packages as root. Run snow as your regular user.");
        return false;
    }

    let mut cache = match aur_info_batch(targets) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("snow: AUR lookup failed: {e}");
            return false;
        }
    };

    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut seen_bases = HashSet::new();
    let mut order = Vec::new();

    for target in targets {
        if let Err(e) = resolve_aur_recursive(
            target,
            handle,
            &mut cache,
            &mut visiting,
            &mut visited,
            &mut seen_bases,
            &mut order,
        ) {
            eprintln!("snow: {e}");
            return false;
        }
    }

    if order.is_empty() {
        return true;
    }

    println!("==> AUR build order ({}):", order.len());
    for pkg in &order {
        println!("    {} ({})", pkg.name, pkg.version);
    }
    if !noconfirm && !confirm("Proceed with AUR build?") {
        return true;
    }

    let root = aur_cache_root();
    if let Err(e) = std::fs::create_dir_all(&root) {
        eprintln!("snow: failed to create cache dir {}: {e}", root.display());
        return false;
    }

    for pkg in &order {
        let build_dir = root.join(&pkg.package_base);
        println!("==> Fetching {}...", pkg.package_base);
        let git_ok = if build_dir.join(".git").exists() {
            Command::new("git")
                .args(["pull", "--ff-only"])
                .current_dir(&build_dir)
                .status()
        } else {
            let repo = format!("https://aur.archlinux.org/{}.git", pkg.package_base);
            Command::new("git")
                .args(["clone", &repo, build_dir.to_str().unwrap_or(".")])
                .status()
        };

        if !matches!(git_ok, Ok(s) if s.success()) {
            eprintln!("snow: failed to fetch AUR repo for {}", pkg.package_base);
            return false;
        }

        let mut mk_args = vec!["-si", "--ignorearch"];
        if needed {
            mk_args.push("--needed");
        }
        if noconfirm {
            mk_args.push("--noconfirm");
        }

        println!("==> Building {} {}...", pkg.name, pkg.version);
        let status = Command::new("makepkg")
            .args(&mk_args)
            .current_dir(&build_dir)
            .status();

        if !matches!(status, Ok(s) if s.success()) {
            eprintln!("snow: makepkg failed for {}", pkg.name);
            return false;
        }
    }
    true
}

fn cmd_local(files: &[String], noconfirm: bool, needed: bool) -> ExitCode {
    let mut args = vec!["-U"];
    if needed {
        args.push("--needed");
    }
    if noconfirm {
        args.push("--noconfirm");
    }
    for f in files {
        args.push(f.as_str());
    }
    if run_pacman(&args) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn cmd_search(query: &str, repo_only: bool, aur_only: bool) -> ExitCode {
    let handle = match init_alpm() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("snow: libalpm init failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let q = query.to_lowercase();

    if !aur_only {
        for db in handle.syncdbs() {
            for pkg in db.pkgs() {
                let name = pkg.name();
                let desc = pkg.desc().unwrap_or("");
                if name.to_lowercase().contains(&q) || desc.to_lowercase().contains(&q) {
                    let tag = if handle.localdb().pkg(name).is_ok() {
                        " [installed]"
                    } else {
                        ""
                    };
                    println!("{}/{} {}{}", db.name(), name, pkg.version(), tag);
                    println!("    {desc}");
                }
            }
        }
    }

    if !repo_only {
        match aur_search(query) {
            Ok(results) => {
                for p in results.iter().take(20) {
                    let tag = if handle.localdb().pkg(p.name.as_str()).is_ok() {
                        " [installed]"
                    } else {
                        ""
                    };
                    println!("aur/{} {}{}", p.name, p.version, tag);
                    println!("    {}", p.description.as_deref().unwrap_or(""));
                }
            }
            Err(e) => {
                eprintln!("snow: AUR search failed: {e}");
                if aur_only {
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    ExitCode::SUCCESS
}

fn cmd_info(pkg: &str) -> ExitCode {
    let handle = match init_alpm() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("snow: libalpm init failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Ok(p) = handle.localdb().pkg(pkg) {
        println!("Repository : local (installed)");
        println!("Name       : {}", p.name());
        println!("Version    : {}", p.version());
        println!("Desc       : {}", p.desc().unwrap_or(""));
        return ExitCode::SUCCESS;
    }

    for db in handle.syncdbs() {
        if let Ok(p) = db.pkg(pkg) {
            println!("Repository : {}", db.name());
            println!("Name       : {}", p.name());
            println!("Version    : {}", p.version());
            println!("Desc       : {}", p.desc().unwrap_or(""));
            return ExitCode::SUCCESS;
        }
    }

    match aur_info_batch(&[pkg.to_string()]) {
        Ok(map) => {
            if let Some(p) = map.get(pkg) {
                println!("Repository : aur");
                println!("Name       : {}", p.name);
                println!("Base       : {}", p.package_base);
                println!("Version    : {}", p.version);
                println!("Maintainer : {}", p.maintainer.as_deref().unwrap_or("orphan"));
                println!("Votes      : {}", p.num_votes.unwrap_or(0));
                println!("URL        : {}", p.url.as_deref().unwrap_or(""));
                println!("Desc       : {}", p.description.as_deref().unwrap_or(""));
                return ExitCode::SUCCESS;
            }
        }
        Err(e) => eprintln!("snow: AUR lookup failed: {e}"),
    }

    eprintln!("snow: package '{pkg}' not found.");
    ExitCode::FAILURE
}

fn cmd_get(pkgs: &[String], noconfirm: bool, needed_flag: bool, rebuild: bool) -> ExitCode {
    let handle = match init_alpm() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("snow: libalpm init failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut local_pkgs = Vec::new();
    let mut repo_pkgs = Vec::new();
    let mut aur_pkgs = Vec::new();

    for pkg in pkgs {
        if is_pkg_archive(pkg) {
            local_pkgs.push(pkg.clone());
        } else if in_sync_repo(&handle, pkg) {
            repo_pkgs.push(pkg.as_str());
        } else {
            aur_pkgs.push(pkg.clone());
        }
    }

    if !local_pkgs.is_empty() && cmd_local(&local_pkgs, noconfirm, needed_flag) != ExitCode::SUCCESS {
        return ExitCode::FAILURE;
    }

    let use_needed = needed_flag || !rebuild;

    if !repo_pkgs.is_empty() {
        let mut args = vec!["-S"];
        if use_needed {
            args.push("--needed");
        }
        if noconfirm {
            args.push("--noconfirm");
        }
        args.extend(repo_pkgs);
        if !run_pacman(&args) {
            return ExitCode::FAILURE;
        }
    }

    if !aur_pkgs.is_empty() {
        let refreshed = init_alpm().unwrap_or(handle);
        if !build_aur_list(&aur_pkgs, &refreshed, noconfirm, use_needed) {
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}

fn cmd_sync(noconfirm: bool, repo_only: bool, aur_only: bool) -> ExitCode {
    if !aur_only {
        println!("==> Syncing repositories...");
        let mut args = vec!["-Syu"];
        if noconfirm {
            args.push("--noconfirm");
        }
        if !run_pacman(&args) {
            return ExitCode::FAILURE;
        }
    }

    if !repo_only {
        println!("==> Checking AUR packages for updates...");
        let handle = match init_alpm() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("snow: libalpm init failed: {e}");
                return ExitCode::FAILURE;
            }
        };

        let foreign = get_foreign_pkgs(&handle);
        if foreign.is_empty() {
            println!("==> No AUR packages installed.");
            return ExitCode::SUCCESS;
        }

        let names: Vec<String> = foreign.iter().map(|(n, _)| n.clone()).collect();
        let aur_map = match aur_info_batch(&names) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("snow: AUR update check failed: {e}");
                return ExitCode::FAILURE;
            }
        };

        let mut outdated = Vec::new();
        for (name, local_ver) in &foreign {
            if let Some(remote) = aur_map.get(name) {
                if vercmp_lt(local_ver, &remote.version) {
                    println!("    {}: {} -> {}", name, local_ver, remote.version);
                    outdated.push(name.clone());
                }
            }
        }

        if outdated.is_empty() {
            println!("==> All AUR packages are up to date.");
            return ExitCode::SUCCESS;
        }

        if !build_aur_list(&outdated, &handle, noconfirm, true) {
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}

fn cmd_clean(noconfirm: bool) -> ExitCode {
    if let Ok(out) = Command::new("pacman").arg("-Qdtq").output() {
        let orphans: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(String::from)
            .collect();
        if !orphans.is_empty() {
            println!("==> Orphan packages: {}", orphans.join(" "));
            if noconfirm || confirm("Remove orphan packages?") {
                let mut args = vec!["-Rns"];
                if noconfirm {
                    args.push("--noconfirm");
                }
                for o in &orphans {
                    args.push(o.as_str());
                }
                if !run_pacman(&args) {
                    return ExitCode::FAILURE;
                }
            }
        } else {
            println!("==> No orphan packages found.");
        }
    }

    println!("==> Cleaning pacman cache...");
    let mut cache_args = vec!["-Sc"];
    if noconfirm {
        cache_args.push("--noconfirm");
    }
    let _ = run_pacman(&cache_args);

    let root = aur_cache_root();
    if root.exists()
        && (noconfirm || confirm(&format!("Clear AUR build cache ({})?", root.display())))
    {
        if let Err(e) = std::fs::remove_dir_all(&root) {
            eprintln!("snow: failed to clear {}: {e}", root.display());
            return ExitCode::FAILURE;
        }
        println!("==> Cleared {}.", root.display());
    }

    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Commands::Search { query, repo, aur } => cmd_search(&query, repo, aur),
        Commands::AurSearch { query } => cmd_search(&query, false, true),
        Commands::Info { pkg } => cmd_info(&pkg),
        Commands::List { aur } => {
            let handle = match init_alpm() {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("snow: libalpm init failed: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if aur {
                for (name, ver) in get_foreign_pkgs(&handle) {
                    println!("{name} {ver}");
                }
            } else {
                for pkg in handle.localdb().pkgs() {
                    println!("{} {}", pkg.name(), pkg.version());
                }
            }
            ExitCode::SUCCESS
        }
        Commands::Get { pkgs, rebuild } => cmd_get(&pkgs, cli.noconfirm, cli.needed, rebuild),
        Commands::Local { files } => cmd_local(&files, cli.noconfirm, cli.needed),
        Commands::AurGet { pkg } => cmd_get(&[pkg], cli.noconfirm, cli.needed, false),
        Commands::Drop { pkgs } => {
            let mut args = vec!["-Rns"];
            if cli.noconfirm {
                args.push("--noconfirm");
            }
            for p in &pkgs {
                args.push(p.as_str());
            }
            if run_pacman(&args) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Commands::Sync { repo, aur } => cmd_sync(cli.noconfirm, repo, aur),
        Commands::Clean => cmd_clean(cli.noconfirm),
    }
}
