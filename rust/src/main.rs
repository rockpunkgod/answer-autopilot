use answer_autopilot::config::Settings;
use answer_autopilot::store::Store;
use serde_json::{Value, json};
use std::error::Error;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;
use std::{env, fs};

fn nonempty_env(key: &str) -> Option<std::ffi::OsString> {
    env::var_os(key).filter(|x| !x.is_empty())
}

fn home() -> io::Result<PathBuf> {
    let path = if let Some(path) = nonempty_env("ANSWER_AUTOPILOT_HOME") {
        PathBuf::from(path)
    } else {
        let local = nonempty_env("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                nonempty_env("USERPROFILE")
                    .map(|profile| PathBuf::from(profile).join("AppData/Local"))
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "找不到本地数据目录"))?;
        local.join("AnswerAutopilot")
    };
    fs::create_dir_all(&path)?;
    Ok(path)
}

fn alive(port: u16) -> bool {
    let deadline = Duration::from_secs(1);
    let probe = || -> io::Result<bool> {
        let mut stream =
            TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), deadline)?;
        stream.set_write_timeout(Some(deadline))?;
        stream.set_read_timeout(Some(deadline))?;
        write!(
            stream,
            "GET /api/overview HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        Ok(line.split_whitespace().nth(1) == Some("200"))
    };
    probe().unwrap_or(false)
}

fn show(value: &Value) -> Result<(), Box<dyn Error>> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    #[cfg(all(windows, feature = "native-ocr"))]
    if args == ["run", "--supervised"] {
        answer_autopilot::service::Control::watch_supervisor()?;
    }
    let help: Value = serde_json::from_str(include_str!("../resources/cli.json"))?;
    if let Some(position) = args.iter().position(|s| s == "--help" || s == "-h") {
        let topic = if position == 0 { "" } else { &args[0] };
        if let Some(text) = help[topic].as_str() {
            print!("{text}");
            return Ok(());
        }
    }
    if matches!(args.first().map(String::as_str), Some("enable" | "disable")) && args.len() == 1 {
        let cmd = &args[0];
        eprintln!(
            "usage: AnswerAutopilot {cmd} [-h] group\nAnswerAutopilot {cmd}: error: the following arguments are required: group"
        );
        std::process::exit(2);
    }
    let home = home()?;
    let settings = Settings::load(&home);
    let cfg = &settings.values;
    match args.first().map(String::as_str) {
        Some("version" | "--version" | "-V") if args.len() == 1 => {
            let build_txt = env::current_exe()
                .ok()
                .and_then(|p| fs::read_to_string(p.parent()?.join("BUILD.txt")).ok())
                .map(|s| s.trim().to_owned());
            show(&json!({
                "version": env!("AA_RELEASE_VERSION"),
                "display_version": env!("AA_DISPLAY_VERSION"),
                "crate_version": env!("CARGO_PKG_VERSION"),
                "git_sha": env!("AA_GIT_SHA"),
                "git_dirty": env!("AA_GIT_DIRTY") == "true",
                "build_time": env!("AA_BUILD_TIME"),
                "target_platform": env!("AA_TARGET_PLATFORM"),
                "schema_version": env!("AA_SCHEMA_VERSION").parse::<u32>().unwrap_or(1),
                "config_version": env!("AA_CONFIG_VERSION").parse::<u32>().unwrap_or(1),
                "native_ocr": cfg!(feature = "native-ocr"),
                "build_txt": build_txt,
            }))
        }
        Some("group-routes") if args.len() == 1 => {
            show(&answer_autopilot::group_routing::routes(&settings))
        }
        #[cfg(all(windows, feature="native-ocr"))]
        Some("group-window") if args.len() == 1 => {
            answer_autopilot::cursor::kernel::routed::serve(&home)
        }
        #[cfg(all(windows, feature="native-ocr"))]
        Some("group-work") if args.len() == 1 => {
            use answer_autopilot::worker::{Job, routed};
            let mut input=String::new();
            io::stdin().lock().read_line(&mut input)?;
            let task: Value=serde_json::from_str(&input)?;
            let id=task["id"].as_i64().ok_or("缺少工单编号")?;
            let group=task["group"].as_str().ok_or("缺少调度群名")?;
            let job=if task["review"]==true{Job::Review(id)}else{Job::Model(id)};
            let result=routed::run(&settings,group,job,&env::current_exe()?);
            println!("{}",match result{Ok(())=>json!({"completed":true}),Err(e)=>json!({"error":e.to_string()})});
            Ok(())
        }
        None | Some("open" | "--background") if args.is_empty() || args==["open"] || args==["--background"] || args==["open","--background"] => {
            let code=answer_autopilot::service::open(&home,&env::current_exe()?,args.iter().any(|a|a=="--background"))?;
            if code!=0{std::process::exit(code)}
            Ok(())
        }
        Some("service") if args == ["service", "--standby"] => {
            use answer_autopilot::service;
            let exe = env::current_exe()?;
            let code = service::run_standby(&home, &exe, &service::bundle_dir(&exe),
                std::sync::Arc::new(service::Production), Ipv4Addr::UNSPECIFIED)?;
            if code != 0 { std::process::exit(code); }
            Ok(())
        }
        Some("service") if args.len()==1 => {
            use answer_autopilot::service;
            let exe=env::current_exe()?;
            let code=service::run(&home,&exe,&service::bundle_dir(&exe),std::sync::Arc::new(service::Production))?;
            if code!=0{std::process::exit(code)}
            Ok(())
        }
        #[cfg(all(windows, feature="native-ocr"))]
        Some("run") if args.len() == 1 || args == ["run", "--quiet"] || args == ["run", "--supervised"] => {
            use answer_autopilot::{cursor::kernel, service, worker::{pool::Pool, routed}};
            let Some(_guard) = service::single_instance("worker", &home)? else {
                return Ok(());
            };
            let executable = env::current_exe()?;
            let jobs = Pool::start(move |job, settings| {
                routed::run_native(settings, job, &executable).map_err(|e| e.to_string())
            })?;
            kernel::run_with_idle(
                &home,
                std::sync::Arc::default(),
                |settings, store, busy| jobs.tick_except(settings, store, busy),
                || jobs.is_idle(),
            )?;
            Ok(())
        }
        #[cfg(all(windows,feature="native-ocr"))]
        Some("peek") if args.len()==1 => {
            print!("{}",answer_autopilot::peek::current(&env::current_exe()?)?);
            Ok(())
        }
        Some("enable" | "disable") if args.len() == 2 => {
            let db = Store::open(&home.join("autopilot.db"))?;
            if let Some(groups) = cfg["groups"].as_array() {
                for group in groups.iter().filter_map(Value::as_str) {
                    db.ensure_group(
                        group,
                        settings.initially_enabled(group),
                    )?;
                }
            }
            db.set_enabled(&args[1], args[0] == "enable")?;
            show(&db.groups()?.into())
        }
        Some("pause" | "resume") if args.len() == 1 => {
            let mut db = Store::open(&home.join("autopilot.db"))?;
            let paused = args[0] == "pause";
            answer_autopilot::workbench_router::performance::manual(
                db.connection_mut(), paused, None,
            ).map_err(|e| e.message)?;
            println!("{}", if paused { "paused" } else { "resumed" });
            Ok(())
        }
        Some("status") if args.len() == 1 => {
            let db = Store::open(&home.join("autopilot.db"))?;
            let port_text = match &cfg["web_port"] {
                Value::Number(n) => n.to_string(),
                Value::String(s) => s.to_string(),
                _ => "8770".to_string(),
            };
            let key_present = fs::read_to_string(home.join("deepseek.key"))
                .is_ok_and(|s| !s.trim().is_empty())
                || env::var("DEEPSEEK_API_KEY").is_ok_and(|s| !s.trim().is_empty());
            let heartbeat = fs::read_to_string(home.join("heartbeat"))
                .ok()
                .map(|s| s.replace("\r\n", "\n").replace('\r', "\n"));
            show(
                &json!({"home":home,"service":port_text.parse().ok().is_some_and(alive),"heartbeat":heartbeat,
                "paused":db.get("paused")?.unwrap_or(false.into()),"groups":db.groups()?,"questions":db.question_counts()?,
                "deepseek_key":key_present,"page":format!("http://127.0.0.1:{port_text}/")}),
            )
        }
        _ => {
            eprintln!("此隔离迁移构建支持 status、enable、disable、pause、resume。");
            std::process::exit(2);
        }
    }
}
