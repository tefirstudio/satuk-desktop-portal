#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use futures_lite::future::race;
use satukportal::backend::{self, ConsentGate, ConsentMode, CoreConfig, PortalCore};
use satukportal::capture;
use satukportal::dialog;
use satukportal::indicator;
use satukportal::locale::{self, Catalog};
use satukportal::policy::{FilePolicyLog, FlagLock, LockSource, PolicySink, current_uid};
use satukportal::signals;
use satukportal::sweep;

const DEFAULT_DIALOG_TIMEOUT_SECS: u64 = 30;
const MAX_DIALOG_TIMEOUT_SECS: u64 = 3600;

struct Options {
    consent: ConsentMode,
    dialog_timeout: u64,
    display: Option<String>,
    runtime_dir: Option<PathBuf>,
    test_control: bool,
    help: bool,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        consent: ConsentMode::Ask,
        dialog_timeout: DEFAULT_DIALOG_TIMEOUT_SECS,
        display: None,
        runtime_dir: None,
        test_control: false,
        help: false,
    };
    let mut index = 0;
    while index < args.len() {
        let value = args[index].as_str();
        match value {
            "--help" | "-h" => options.help = true,
            "--test-control" => options.test_control = true,
            "--consent" => {
                index += 1;
                let mode = args.get(index).ok_or("--consent")?;
                let consent = ConsentMode::parse(mode).ok_or(mode.as_str())?;
                options.consent = consent;
            }
            "--dialog-timeout-secs" => {
                index += 1;
                let value = args.get(index).ok_or("--dialog-timeout-secs")?;
                let secs: u64 = value.parse().map_err(|_| value.as_str())?;
                if secs == 0 || secs > MAX_DIALOG_TIMEOUT_SECS {
                    return Err(value.to_owned());
                }
                options.dialog_timeout = secs;
            }
            "--display" => {
                index += 1;
                let display = args.get(index).ok_or("--display")?;
                options.display = Some(display.clone());
            }
            "--runtime-dir" => {
                index += 1;
                let dir = args.get(index).ok_or("--runtime-dir")?;
                options.runtime_dir = Some(PathBuf::from(dir));
            }
            other => return Err(other.to_owned()),
        }
        index += 1;
    }
    Ok(options)
}

fn main() -> ExitCode {
    let catalog = Catalog::embedded();
    let lang = locale::system_language();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(options) => options,
        Err(value) => {
            eprintln!("{}", catalog.fill(lang, locale::BAD_OPTION, &value));
            eprintln!("{}", catalog.text(lang, locale::USAGE));
            return ExitCode::from(2);
        }
    };
    if options.help {
        println!("{}", catalog.text(lang, locale::DESCRIPTION));
        println!("{}", catalog.text(lang, locale::USAGE));
        return ExitCode::SUCCESS;
    }
    let watch = match signals::watch() {
        Ok(watch) => watch,
        Err(error) => {
            eprintln!("satuk-portal: cannot install the SIGTERM handler: {error}");
            return ExitCode::from(1);
        }
    };
    let base = match options
        .runtime_dir
        .clone()
        .or_else(|| std::env::var("XDG_RUNTIME_DIR").ok().map(PathBuf::from))
    {
        Some(base) => base,
        None => {
            eprintln!("XDG_RUNTIME_DIR is not set and --runtime-dir was not given");
            return ExitCode::from(1);
        }
    };
    let dir = base.join("satuk-portal");
    let policy: Arc<dyn PolicySink> = match FilePolicyLog::open(&dir) {
        Ok(log) => Arc::new(log),
        Err(error) => {
            eprintln!("satuk-portal: cannot open the policy log: {error}");
            return ExitCode::from(1);
        }
    };
    let flag = Arc::new(FlagLock::new(false));
    let lock: Arc<dyn LockSource> = flag.clone();
    sweep::startup_sweep(&dir, policy.as_ref());
    let gate: Arc<dyn ConsentGate> = Arc::new(dialog::Gate::new(
        options.display.clone(),
        options.dialog_timeout,
        lang,
    ));
    let core = Arc::new(PortalCore::new(CoreConfig {
        consent: options.consent,
        runtime_dir: dir,
        lang,
        policy,
        gate,
        lock,
        flag: Some(flag.clone()),
    }));
    match capture::connect_x(options.display.as_deref()) {
        Ok(session) => core.attach_x(session),
        Err(error) => eprintln!("{}: {error}", catalog.text(lang, locale::CAPTURE_FAILED)),
    }
    core.attach_indicator(indicator::attach(
        options.display.clone(),
        lang,
        core.clone(),
    ));
    let terminator_core = core.clone();
    std::thread::spawn(move || {
        let mut watch = watch;
        if watch.forever().next().is_some() {
            terminator_core.terminate();
            std::process::exit(0);
        }
    });

    zbus::block_on(async {
        let connection = match backend::build_connection(core.clone(), options.test_control).await {
            Ok(connection) => connection,
            Err(error) => {
                eprintln!("satuk-portal: d-bus setup failed: {error}");
                return ExitCode::from(1);
            }
        };
        let name_watch = backend::watch_name_owner_changed(connection.clone(), core.clone());
        let flag_for_watch = flag.clone();
        let core_for_watch = core.clone();
        let logind_watch = async move {
            if let Some(setup) = backend::try_logind(current_uid()).await {
                flag_for_watch.set(setup.initial_locked);
                let _ = backend::watch_logind(
                    setup.connection,
                    setup.session,
                    flag_for_watch,
                    core_for_watch,
                )
                .await;
            }
            loop {
                std::future::pending::<()>().await;
            }
        };
        let outcome = race(name_watch, logind_watch).await;
        core.shutdown();
        match outcome {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("satuk-portal: {error}");
                ExitCode::from(1)
            }
        }
    })
}
