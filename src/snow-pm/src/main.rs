use alpm::{Alpm, SigLevel};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

#[derive(Parser)]
#[command(name = "snow", about = "BlizzOS native libalpm + AUR package manager")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Search official, [sheng], and [blizzos] repos via libalpm
    Search { query: String },
    /// Show package info from local or sync DB via libalpm
    Info { pkg: String },
    /// List installed packages via libalpm
    List,
    /// Search the AUR (RPC v5)
    AurSearch { query: String },
    /// Install packages from repositories
    Get { pkgs: Vec<String> },
    /// Remove packages and unused dependencies
    Drop { pkgs: Vec<String> },
    /// Full system upgrade
    Sync,
    /// Clone/update and build an AUR package with makepkg
    AurGet { pkg: String },
}

#[derive(Deserialize)]
struct AurResponse {
    results: Vec<AurPkg>,
}

#[derive(Deserialize)]
struct AurPkg {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Version")]
    version: String,
    #[serde(rename = "Description")]
    description: Option<String>,
}

fn init_alpm() -> Result<Alpm, Box<dyn std::error::Error>> {
    let conf = pacmanconf::Config::from_file("/etc/pacman.conf")?;
    let mut handle = Alpm::new(conf.root_dir, conf.db_path)?;
    for repo in conf.repos {
        handle.register_syncdb(repo.name, SigLevel::USE_DEFAULT)?;
    }
    Ok(handle)
}

fn run_cmd(prog: &str, args: &[&str]) -> ExitCode {
    match Command::new(prog).args(args).status() {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Commands::Search { query } => {
            let handle = match init_alpm() {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("snow: libalpm init failed: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let q = query.to_lowercase();
            for db in handle.syncdbs() {
                for pkg in db.pkgs() {
                    let name = pkg.name();
                    let desc = pkg.desc().unwrap_or("");
                    if name.to_lowercase().contains(&q) || desc.to_lowercase().contains(&q) {
                        println!("{}/{} {}", db.name(), name, pkg.version());
                        println!("    {desc}");
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Commands::Info { pkg } => {
            let handle = match init_alpm() {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("snow: libalpm init failed: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if let Ok(p) = handle.localdb().pkg(pkg.as_str()) {
                println!("Repository : local (installed)");
                println!("Name       : {}", p.name());
                println!("Version    : {}", p.version());
                println!("Desc       : {}", p.desc().unwrap_or(""));
                return ExitCode::SUCCESS;
            }
            for db in handle.syncdbs() {
                if let Ok(p) = db.pkg(pkg.as_str()) {
                    println!("Repository : {}", db.name());
                    println!("Name       : {}", p.name());
                    println!("Version    : {}", p.version());
                    println!("Desc       : {}", p.desc().unwrap_or(""));
                    return ExitCode::SUCCESS;
                }
            }
            eprintln!("snow: package '{pkg}' not found.");
            ExitCode::FAILURE
        }
        Commands::List => {
            let handle = match init_alpm() {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("snow: libalpm init failed: {e}");
                    return ExitCode::FAILURE;
                }
            };
            for pkg in handle.localdb().pkgs() {
                println!("{} {}", pkg.name(), pkg.version());
            }
            ExitCode::SUCCESS
        }
        Commands::AurSearch { query } => {
            let url = format!("https://aur.archlinux.org/rpc/v5/search/{query}");
            let resp = ureq::get(&url)
                .call()
                .map_err(|e| e.to_string())
                .and_then(|r| r.into_json::<AurResponse>().map_err(|e| e.to_string()));
            match resp {
                Ok(data) => {
                    for p in data.results.iter().take(20) {
                        println!("aur/{} {}", p.name, p.version);
                        println!("    {}", p.description.as_deref().unwrap_or(""));
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("snow: AUR query failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Get { pkgs } => {
            let mut args = vec!["pacman", "-S"];
            args.extend(pkgs.iter().map(String::as_str));
            run_cmd("sudo", &args)
        }
        Commands::Drop { pkgs } => {
            let mut args = vec!["pacman", "-Rns"];
            args.extend(pkgs.iter().map(String::as_str));
            run_cmd("sudo", &args)
        }
        Commands::Sync => run_cmd("sudo", &["pacman", "-Syu"]),
        Commands::AurGet { pkg } => {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            let build_dir = PathBuf::from(home).join(".cache/snow/aur").join(&pkg);
            let _ = std::fs::create_dir_all(build_dir.parent().unwrap());

            let git_ok = if build_dir.exists() {
                Command::new("git")
                    .args(["pull", "--ff-only"])
                    .current_dir(&build_dir)
                    .status()
            } else {
                let repo = format!("https://aur.archlinux.org/{pkg}.git");
                Command::new("git")
                    .args(["clone", &repo, build_dir.to_str().unwrap()])
                    .status()
            };
            if !matches!(git_ok, Ok(s) if s.success()) {
                eprintln!("snow: failed to fetch AUR repo for {pkg}");
                return ExitCode::FAILURE;
            }
            let status = Command::new("makepkg")
                .args(["-si", "--ignorearch"])
                .current_dir(&build_dir)
                .status();
            if matches!(status, Ok(s) if s.success()) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
