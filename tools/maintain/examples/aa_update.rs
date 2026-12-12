//! Synchronous Windows entry point for the repository's cargo aa ops update.
//! Build first, then invoke this executable directly from the checkout root.
//! Starting it via cargo run would put Cargo's own job ahead of the host policy.
#[cfg(windows)]
#[path = "../../../rust/shared/job_lifetime.rs"]
mod job_lifetime;
#[cfg(any(windows, test))]
#[path = "../src/ops/update_args.rs"]
mod update_args;

#[cfg(any(windows, test))]
use clap::Parser;
#[cfg(any(windows, test))]
use std::{ffi::OsString, path::Path, process::Command};

#[cfg(any(windows, test))]
#[derive(Parser)]
#[command(about = "Run only cargo aa ops update, synchronously, from this checkout")]
struct Request {
    #[command(flatten)]
    update: update_args::Update,
}

#[cfg(any(windows, test))]
fn same_alias(root: &Path) -> bool {
    let dir = root.join(".cargo");
    !dir.join("config").exists()
        && std::fs::read(dir.join("config.toml"))
            .is_ok_and(|bytes| bytes == include_bytes!("../../../.cargo/config.toml"))
}

#[cfg(any(windows, test))]
fn command(root: &Path, args: &[OsString]) -> std::io::Result<Command> {
    let cargo = Path::new(env!("CARGO"));
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if !cargo.is_absolute()
        || !cargo.is_file()
        || built.canonicalize()? != root.canonicalize()?
        || !same_alias(root)
    {
        return Err(std::io::Error::other(
            "Build and run the updater from the same checkout with its original Cargo alias",
        ));
    }
    let mut cmd = Command::new(cargo);
    cmd.current_dir(root)
        .args(["aa", "ops", "update"])
        .args(args);
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "AA_OPS_LAUNCH",
        "CARGO_ALIAS_AA",
    ] {
        cmd.env_remove(name);
    }
    Ok(cmd)
}

#[cfg(windows)]
fn start<T>(
    confirmed: bool,
    limits: Option<u32>,
    create: impl FnMut(u32) -> std::io::Result<T>,
) -> std::io::Result<T> {
    job_lifetime::start(if confirmed { limits } else { None }, 0, create)
}

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    let args: Vec<_> = std::env::args_os().collect();
    let request = Request::parse_from(&args);
    let root = std::env::current_dir()?;
    let mut cmd = command(&root, &args[1..])?;
    // Preserve console, streams and cancellation. A dry run starts no service.
    // The update and any automatic rollback remain a single ops invocation.
    let mut child = start(
        request.update.confirm_deploy,
        job_lifetime::launcher_limits(),
        |flags| cmd.creation_flags(flags).spawn(),
    )?;
    // Never retry a launched command, even when its exit status cannot be read.
    let status = child.wait()?;
    std::process::exit(status.code().unwrap_or(1))
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Use cargo aa ops update directly on this platform.");
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_infra_037_update_keeps_the_fixed_alias_and_respects_the_outer_job() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join(".cargo");
        std::fs::create_dir(&config).unwrap();
        let file = config.join("config.toml");
        std::fs::write(&file, include_bytes!("../../../.cargo/config.toml")).unwrap();
        assert!(same_alias(tmp.path()));
        std::fs::write(&file, b"[alias]\naa = 'test'").unwrap();
        assert!(!same_alias(tmp.path()));
        std::fs::write(&file, include_bytes!("../../../.cargo/config.toml")).unwrap();
        std::fs::write(config.join("config"), b"[alias]\naa = 'build'").unwrap();
        assert!(!same_alias(tmp.path()));
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::{
                JobObjects::{
                    JOB_OBJECT_LIMIT_BREAKAWAY_OK as ALLOW,
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE as CLOSE,
                },
                Threading::CREATE_BREAKAWAY_FROM_JOB as INDEPENDENT,
            };
            for (confirmed, limits, expected) in [
                (true, Some(CLOSE | ALLOW), INDEPENDENT),
                (false, Some(CLOSE | ALLOW), 0),
                (true, Some(CLOSE), 0),
                (true, None, 0),
                (true, Some(ALLOW), 0),
            ] {
                let mut calls = Vec::new();
                let status = start(confirmed, limits, |flags| {
                    calls.push(flags);
                    Ok(2)
                })
                .unwrap();
                assert_eq!(status, 2);
                assert_eq!(calls, [expected]);
            }
        }
    }

    #[test]
    fn fs_infra_036_foreground_update_is_one_fixed_command_and_never_grants_consent() {
        let mut args: Vec<OsString> = [
            "aa_update",
            "--home",
            "数据 空格",
            "--install-dir",
            "安装",
            "--backup-root",
            "备份",
            "--package",
            "候选 目录",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dry = Request::try_parse_from(&args).unwrap();
        assert!(!dry.update.confirm_deploy && !dry.update.allow_during_duty);
        let cmd = command(&root, &args[1..]).unwrap();
        let tokens: Vec<_> = cmd.get_args().map(|a| a.to_os_string()).collect();
        assert_eq!(&tokens[..3], &["aa", "ops", "update"]);
        assert_eq!(&tokens[3..], &args[1..]);
        assert!(command(&std::env::temp_dir(), &args[1..]).is_err());
        for extra in [
            "rollback",
            "--restore-db",
            "--manifest-path",
            "--exec",
            "--config",
            "--confirm-rollback",
            "--other",
        ] {
            let mut bad = args.clone();
            bad.push(extra.into());
            assert!(Request::try_parse_from(bad).is_err());
        }
        args.push("--confirm-deploy".into());
        assert!(
            Request::try_parse_from(&args)
                .unwrap()
                .update
                .confirm_deploy
        );
    }
}
