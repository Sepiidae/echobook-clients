//! Maintainer tool for EchoBook licence keys (see `echobook_core::license`).
//!
//! ```text
//! echobook-license keygen --out ~/.config/echobook/license-signing.key
//! echobook-license issue  --key <file> --email sponsor@example.com --all --days 400
//! echobook-license verify --public <hex> --email sponsor@example.com EB1-....
//! echobook-license features
//! ```
//!
//! The secret key file must never be committed or shared. Keep a backup somewhere safe: without
//! it no new keys can be issued, and replacing it means a client release that drops the old one.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use data_encoding::HEXLOWER;
use echobook_core::date;
use echobook_core::features::Feature;
use echobook_core::license::{License, public_key_for};

#[derive(Parser)]
#[command(version, about = "Issue EchoBook licence keys for GitHub Sponsors")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a new signing key and print its public half for `license::PUBLIC_KEY`.
    Keygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// Issue a key for a sponsor's email address.
    Issue(Issue),
    /// Check a key (as a client would).
    Verify {
        /// Public key, 64 hex characters (printed by keygen).
        #[arg(long)]
        public: String,
        #[arg(long)]
        email: String,
        key: String,
    },
    /// List features and their bit numbers.
    Features,
}

#[derive(Args)]
struct Issue {
    /// Secret key file from `keygen` (or set ECHOBOOK_LICENSE_SIGNING_KEY to its path).
    #[arg(long, env = "ECHOBOOK_LICENSE_SIGNING_KEY")]
    key: PathBuf,
    /// The sponsor's email, which must match their EchoBook account.
    #[arg(long)]
    email: String,
    /// Comma-separated feature ids (see `features`).
    #[arg(long, value_delimiter = ',', conflicts_with_all = ["all", "mask"])]
    features: Vec<String>,
    /// Every feature, including ones added after the key is issued.
    #[arg(long, conflicts_with = "mask")]
    all: bool,
    /// Raw 128-bit mask, hex (e.g. 0x3).
    #[arg(long)]
    mask: Option<String>,
    /// Last valid day, YYYY-MM-DD.
    #[arg(long, conflicts_with_all = ["days", "never"])]
    expires: Option<String>,
    /// Valid for this many days from today.
    #[arg(long, conflicts_with = "never")]
    days: Option<u32>,
    /// Never expires.
    #[arg(long)]
    never: bool,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Keygen { out } => keygen(&out),
        Command::Issue(args) => issue(args),
        Command::Verify { public, email, key } => {
            let public = parse_hex32(&public)?;
            let license = License::parse(&key).map_err(|e| e.to_string())?;
            license
                .verify(&email, &public, date::today())
                .map_err(|e| e.to_string())?;
            println!("valid for {}", email.trim().to_lowercase());
            println!(
                "expires: {}",
                license.expires.map_or("never".into(), date::format_ymd)
            );
            print_mask(license.mask);
            Ok(())
        }
        Command::Features => {
            for f in Feature::ALL {
                println!("{:>3}  {:<20} {}", f.bit(), f.id(), f.title());
            }
            Ok(())
        }
    }
}

fn keygen(out: &PathBuf) -> Result<(), String> {
    if out.exists() {
        return Err(format!(
            "{} already exists; refusing to overwrite a signing key",
            out.display()
        ));
    }
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|e| e.to_string())?;
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(out).map_err(|e| e.to_string())?;
    writeln!(file, "{}", HEXLOWER.encode(&secret)).map_err(|e| e.to_string())?;

    let public = public_key_for(&secret);
    println!(
        "Secret key written to {} (keep it private, and back it up).",
        out.display()
    );
    println!("Public key (hex): {}", HEXLOWER.encode(&public));
    println!("Paste into crates/echobook-core/src/license.rs:");
    let bytes: Vec<String> = public.iter().map(|b| format!("0x{b:02x}")).collect();
    println!("pub const PUBLIC_KEY: [u8; 32] = [{}];", bytes.join(", "));
    Ok(())
}

fn issue(args: Issue) -> Result<(), String> {
    let text = fs::read_to_string(&args.key).map_err(|e| format!("{}: {e}", args.key.display()))?;
    let secret = parse_hex32(text.trim())?;

    let mask = if args.all {
        u128::MAX
    } else if let Some(hex) = &args.mask {
        u128::from_str_radix(hex.trim_start_matches("0x"), 16).map_err(|e| e.to_string())?
    } else if !args.features.is_empty() {
        let mut mask = 0;
        for id in &args.features {
            let f = Feature::from_id(id.trim()).ok_or_else(|| format!("unknown feature {id}"))?;
            mask |= f.mask();
        }
        mask
    } else {
        return Err("choose --features, --all or --mask".into());
    };

    let expires = match (&args.expires, args.days, args.never) {
        (Some(d), _, _) => Some(date::parse_ymd(d).ok_or("--expires must be YYYY-MM-DD")?),
        (None, Some(days), _) => Some(date::today() + days),
        (None, None, true) => None,
        (None, None, false) => return Err("choose --expires, --days or --never".into()),
    };
    if !args.email.contains('@') {
        return Err("--email doesn't look like an email address".into());
    }

    let license = License::issue(&secret, &args.email, mask, expires);
    license
        .verify(&args.email, &public_key_for(&secret), date::today())
        .map_err(|e| e.to_string())?;
    println!("{}", license.to_key_string());
    eprintln!(
        "for {} · expires {} · mask {:#x}",
        args.email.trim().to_lowercase(),
        expires.map_or("never".into(), date::format_ymd),
        mask
    );
    Ok(())
}

fn print_mask(mask: u128) {
    println!("mask: {mask:#x}");
    for f in Feature::ALL {
        println!(
            "  [{}] {}",
            if mask & f.mask() != 0 { "x" } else { " " },
            f.title()
        );
    }
}

fn parse_hex32(text: &str) -> Result<[u8; 32], String> {
    HEXLOWER
        .decode(text.trim().to_lowercase().as_bytes())
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| "expected 64 hex characters".into())
}
