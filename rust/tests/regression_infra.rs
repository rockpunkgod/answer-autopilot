use answer_autopilot::{
    balance::HttpBalance,
    config::Settings,
    history_api::ApiError,
    overview::Runtime,
    service::{
        keeper::{Actions, Dependency, Keeper},
        mail,
    },
    store::Store,
    workbench_router::{
        Host, HostOperation, Workbench,
        http::{self, LocalRequest},
        lan,
    },
};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{collections::VecDeque, fs, io};

#[test]
fn fs_infra_073_usage_writer_tracks_replacements_and_truncation() {
    use answer_autopilot::usage::Usage;
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("合成用量");
    fs::create_dir(&folder).unwrap();
    let usage = Usage::new(&folder);
    let at = 1_795_950_000.0;
    let write = |id| {
        usage
            .for_question(id)
            .record_at(at, "fixture", "answer", "", &Default::default(), None)
    };
    let ids = || {
        usage
            .lines_at(at, at)
            .iter()
            .map(|v| v["question_id"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    write(1);
    let path = fs::read_dir(&folder)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let first = fs::read(&path).unwrap();
    let archive = path.with_extension("old");
    fs::rename(&path, &archive).unwrap();
    fs::write(&path, &first).unwrap();
    // A replacement can have the same byte count and Windows creation time.
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        let created = fs::metadata(&archive).unwrap().created().unwrap();
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(fs::FileTimes::new().set_created(created))
            .unwrap();
        assert_eq!(file.metadata().unwrap().created().unwrap(), created);
    }
    write(2);
    assert_eq!(ids(), [1, 2]);
    assert_eq!(fs::read(&archive).unwrap(), first);
    fs::write(&path, []).unwrap();
    write(3);
    assert_eq!(ids(), [3]);
    let another = Usage::new(&folder).for_question(4);
    another.record_at(at, "fixture", "answer", "", &Default::default(), None);
    write(5);
    assert_eq!(ids(), [3, 4, 5]);
}

#[test]
fn fs_infra_074_usage_follows_parent_retarget() {
    use answer_autopilot::usage::Usage;
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    for d in [&a, &b] {
        fs::create_dir_all(d.join("ledger")).unwrap();
    }
    let alias = root.path().join("alias");
    let link = |dir: &std::path::Path| {
        #[cfg(windows)]
        {
            use std::{os::windows::process::CommandExt, process::Command};
            let status = Command::new("cmd")
                .current_dir(root.path())
                .env("AA_TEST_TARGET", dir)
                .args(["/D", "/C"])
                .raw_arg(r#"mklink /J alias "%AA_TEST_TARGET%""#)
                .output()
                .unwrap();
            assert!(status.status.success());
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir, &alias).unwrap();
    };
    let unlink = || {
        #[cfg(windows)]
        fs::remove_dir(&alias).unwrap();
        #[cfg(unix)]
        fs::remove_file(&alias).unwrap();
    };
    link(&a);
    let usage = Usage::new(alias.join("ledger"));
    let write = |id| {
        usage.for_question(id).record_at(
            1_795_950_000.,
            "fixture",
            "answer",
            "",
            &Default::default(),
            None,
        )
    };
    write(1);
    let old = fs::read_dir(a.join("ledger"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let new = b.join("ledger").join(old.file_name().unwrap());
    let first = fs::read(&old).unwrap();
    fs::write(&new, &first).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        let created = fs::metadata(&old).unwrap().created().unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&new)
            .unwrap()
            .set_times(fs::FileTimes::new().set_created(created))
            .unwrap();
    }
    unlink();
    link(&b);
    write(2);
    unlink();
    assert_eq!(fs::read(old).unwrap().len(), first.len());
    assert_eq!(fs::read_to_string(new).unwrap().lines().count(), 2);
}

#[test]
fn fs_infra_026_instance_locks_follow_the_physical_home_and_role() {
    use answer_autopilot::service::single_instance;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("data home");
    let other = root.path().join("other");
    let alias = root.path().join("alias");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&other).unwrap();
    let resolved = fs::canonicalize(&home).unwrap();
    #[cfg(windows)]
    {
        use std::{os::windows::process::CommandExt, process::Command};
        let status = Command::new("cmd")
            .current_dir(root.path())
            .env("AA_TEST_TARGET", &home)
            .args(["/D", "/C"])
            .raw_arg(r#"mklink /J alias "%AA_TEST_TARGET%""#)
            .output()
            .unwrap();
        assert!(status.status.success(), "mklink /J failed: {status:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&home, &alias).unwrap();
    assert_eq!(fs::canonicalize(&alias).unwrap(), resolved);

    let service = single_instance("service", &home).unwrap().unwrap();
    let worker = single_instance("worker", &alias).unwrap().unwrap();
    for role in ["service", "worker"] {
        for path in [&home, &resolved, &alias] {
            assert!(single_instance(role, path).unwrap().is_none());
        }
        assert!(single_instance(role, &other).unwrap().is_some());
        #[cfg(windows)]
        {
            // A pre-upgrade ops launch already used this canonical key.
            use sha1::{Digest, Sha1};
            use windows_sys::Win32::{
                Foundation::CloseHandle,
                System::Threading::{MUTEX_MODIFY_STATE, OpenMutexW},
            };
            let hash = format!(
                "{:x}",
                Sha1::digest(resolved.to_string_lossy().to_lowercase().as_bytes())
            );
            let key: Vec<_> = format!("Local\\AnswerAutopilot-{role}-{}\0", &hash[..12])
                .encode_utf16()
                .collect();
            // SAFETY: key is NUL terminated and the successful open owns one handle.
            let handle = unsafe { OpenMutexW(MUTEX_MODIFY_STATE, 0, key.as_ptr()) };
            assert!(!handle.is_null(), "ops mutex is missing for {role}");
            assert_ne!(unsafe { CloseHandle(handle) }, 0);
        }
    }
    drop(service);
    assert!(single_instance("service", &resolved).unwrap().is_some());
    assert!(single_instance("worker", &home).unwrap().is_none());
    drop(worker);
    assert!(single_instance("worker", &resolved).unwrap().is_some());
    #[cfg(windows)]
    fs::remove_dir(&alias).unwrap();
    assert!(home.is_dir());
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_infra_069_erase_receipts_follow_junctions_without_claiming_a_shared_stage() {
    use answer_vision::clean_png;
    use std::{os::windows::process::CommandExt, process::Command};
    let root = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let physical = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let made = Command::new("cmd")
        .current_dir(root.path())
        .env("AA_TARGET", physical.path())
        .args(["/D", "/C"])
        .raw_arg(r#"mklink /J youdao-erase "%AA_TARGET%""#)
        .output()
        .unwrap();
    assert!(made.status.success());
    let logical = root.path().join("youdao-erase");
    for suffix in ["json", "response.json", "png"] {
        let name = format!("{}.{suffix}", "a".repeat(64));
        let path = logical.join(&name);
        let output = physical.path().join(&name);
        clean_png::save_locked(&path, b"first").unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"first");
        let old = physical.path().join(format!("{name}.stage"));
        fs::write(&old, b"preserve").unwrap();
        clean_png::save_locked(&path, b"second").unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"second");
        assert_eq!(fs::read(&old).unwrap(), b"preserve");
        clean_png::save_locked(&output, b"third").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"third");
    }
    assert_eq!(fs::read_dir(physical.path()).unwrap().count(), 6);
    fs::remove_dir(&logical).unwrap();
    assert!(physical.path().is_dir());
}

/// AA-107. Exercise a real Windows junction, across volumes when the build
/// directory and the OS temp directory are on different drives.
#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_infra_023_stage_and_publish_cache_in_the_resolved_folder() {
    use answer_autopilot::{cursor::photo_intake::persist_png, worker::search_native::journal};
    use answer_vision::photos;
    use std::{os::windows::process::CommandExt, process::Command};

    let scratch = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let home = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let made = Command::new("cmd")
        .current_dir(home.path())
        .env("AA_TEST_TARGET", scratch.path())
        .args(["/D", "/C"])
        .raw_arg(r#"mklink /J cache "%AA_TEST_TARGET%""#)
        .output()
        .unwrap();
    assert!(made.status.success(), "mklink /J failed: {made:?}");
    let link = home.path().join("cache");
    let physical = fs::canonicalize(scratch.path()).unwrap();
    let path = link.join("lookup.json");
    let (tmp, target) = photos::stage_beside(&path).unwrap();
    assert_eq!(tmp.path().parent(), Some(physical.as_path()));
    assert_eq!(target, physical.join("lookup.json"));
    drop(tmp);

    journal::save(&path, &json!({"state":"started"})).unwrap();
    let final_value = json!({"state":"done","hits":[]});
    journal::save(&path, &final_value).unwrap();
    for file in [path, target] {
        let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(saved, final_value);
    }
    let preview = link.join("previews");
    let image = image::RgbImage::new(4, 4);
    let logical = persist_png(&image, &preview).unwrap();
    assert_eq!(logical.parent(), Some(preview.as_path()));
    assert_eq!(image::open(&logical).unwrap().to_rgb8(), image);
    fs::write(&logical, b"existing").unwrap();
    assert_eq!(persist_png(&image, &preview).unwrap(), logical);
    assert_eq!(fs::read(&logical).unwrap(), b"existing");
    assert_eq!(fs::read_dir(&physical).unwrap().count(), 2);
    assert_eq!(fs::read_dir(&preview).unwrap().count(), 1);
    // Replay through the real lookup journal, using a synthetic response.
    // Reopen via the physical directory and fail if a second request is made.
    let query = b"synthetic-image";
    let result = json!({"metadata":{"imageSha256":journal::sha(query),
        "protocolVersion":journal::PROTOCOL},"decoded":{},"summary":{"matchCount":0}});
    let (first, receipt) = journal::call_once(&link, query, false, |_| Ok(result.clone())).unwrap();
    assert_eq!(receipt["reused"], false);
    for dir in [&physical, &link] {
        let (stored, proof) =
            journal::call_once(dir, query, false, |_| panic!("unexpected lookup")).unwrap();
        assert_eq!(stored, first);
        assert_eq!(proof["reused"], true);
        assert_eq!(proof["response_sha256"], receipt["response_sha256"]);
    }
    fs::remove_dir(&link).unwrap();
    assert!(physical.join("lookup.json").is_file());
}

/// Only private offscreen windows are used. Never discover a desktop chat window.
#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_infra_024_private_window_restore_and_stale_frame() {
    use answer_autopilot::cursor::wecom::{Window, physical_dpi};
    use windows_sys::Win32::{
        Foundation::HWND,
        Graphics::Gdi::{
            GetStockObject, GetUpdateRect, PatBlt, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
            RedrawWindow, ValidateRect, WHITE_BRUSH, WHITENESS,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    };

    unsafe extern "system" fn paint(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
        // SAFETY: WM_PRINT supplies the destination DC. All other messages
        // are forwarded unchanged to the default window procedure.
        unsafe {
            if msg == WM_PRINT || msg == WM_PRINTCLIENT {
                PatBlt(w as _, 0, 0, 480, 360, WHITENESS);
                return 0;
            }
            DefWindowProcW(hwnd, msg, w, l)
        }
    }

    struct Private(HWND);
    impl Drop for Private {
        fn drop(&mut self) {
            // SAFETY: the test owns the HWND and destroys it on the creating thread.
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }
    physical_dpi();
    let class: Vec<u16> = "AnswerPrivateCaptureTest\0".encode_utf16().collect();
    // SAFETY: class name lives longer than the windows, procedure is static.
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(paint),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        hbrBackground: unsafe { GetStockObject(WHITE_BRUSH) },
        ..Default::default()
    };
    assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
    let create = || {
        // SAFETY: private window, offscreen and nonactivating.
        let h = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                -16000,
                -16000,
                480,
                360,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        assert!(!h.is_null());
        Private(h)
    };
    let first = create();
    let mut window = Window::fixed(first.0 as isize);
    // SAFETY: only the private test window is minimized.
    unsafe {
        ShowWindow(first.0, SW_SHOWMINNOACTIVE);
        assert_ne!(IsIconic(first.0), 0);
    }
    window.ensure_visible().unwrap();
    // This isolated window runs on the test thread, so drive its first paint
    // synchronously instead of waiting for an application message loop.
    unsafe {
        assert_eq!(IsIconic(first.0), 0);
        assert_ne!(
            RedrawWindow(
                first.0,
                std::ptr::null(),
                std::ptr::null_mut(),
                RDW_ERASE | RDW_INVALIDATE | RDW_UPDATENOW
            ),
            0
        );
    }
    let shot = window.capture().unwrap();
    assert_eq!(shot.window, first.0 as isize);
    assert_eq!((shot.pixels.width, shot.pixels.height), (480, 360));
    assert!(shot.pixels.rgb.iter().all(|&v| v == 255));
    assert!(window.recapture(&shot).is_ok());
    // SAFETY: only invalidate our private window, without taking focus.
    unsafe {
        assert_ne!(ValidateRect(first.0, std::ptr::null()), 0);
        assert_eq!(GetUpdateRect(first.0, std::ptr::null_mut(), 0), 0);
        window.request_repaint(&shot).unwrap();
        assert_ne!(GetUpdateRect(first.0, std::ptr::null_mut(), 0), 0);
    }
    // An invisible, click-through window can exercise both outer monitors
    // without obscuring applications or taking input.
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let center = GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN) / 2;
        SetWindowLongW(
            first.0,
            GWL_EXSTYLE,
            (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) as i32,
        );
        assert_ne!(SetLayeredWindowAttributes(first.0, 0, 0, LWA_ALPHA), 0);
        for left in [x + 20, x + GetSystemMetrics(SM_CXVIRTUALSCREEN) - 500] {
            assert_ne!(
                SetWindowPos(
                    first.0,
                    std::ptr::null_mut(),
                    left,
                    center - 180,
                    480,
                    360,
                    SWP_NOACTIVATE | SWP_NOZORDER
                ),
                0
            );
            assert_ne!(
                RedrawWindow(
                    first.0,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    RDW_ERASE | RDW_INVALIDATE | RDW_UPDATENOW
                ),
                0
            );
            let dpi = GetDpiForWindow(first.0);
            assert!(dpi > 0);
            let frame = window.recapture(&shot).unwrap();
            assert_eq!((frame.pixels.width, frame.pixels.height), (480, 360));
            assert_eq!(frame.pixels.click_lparam((240., 180.)), (180 << 16) | 240);
            eprintln!("private PrintWindow test at {dpi} DPI");
        }
    }
    let second = create();
    let mut new_window = Window::fixed(second.0 as isize);
    assert!(new_window.recapture(&shot).is_err());
    assert!(new_window.request_repaint(&shot).is_err());
    assert!(new_window.click(&shot, (12., 24.), false).is_err());
    assert!(new_window.scroll(&shot, (12., 24.), 1).is_err());
    drop(first);
    assert!(window.capture().is_err());
    assert!(window.recapture(&shot).is_err());
    assert!(window.request_repaint(&shot).is_err());
    assert!(window.type_text("x").is_err());
    assert!(window.key("back", 1).is_err());
    drop(second);
    // SAFETY: both private windows have been destroyed.
    assert_ne!(unsafe { UnregisterClassW(class.as_ptr(), instance) }, 0);

    // Change the logical client size without changing the captured pixels.
    use answer_autopilot::cursor::pixels::Pixels;
    let bgrx = vec![255; 960 * 720 * 4];
    for (w, h) in [(960, 720), (768, 576), (640, 480), (480, 360)] {
        let p = Pixels::from_bgrx(&bgrx, 960, 720, (w, h)).unwrap();
        assert_eq!(
            p.click_lparam((480., 360.)),
            ((h as isize / 2) << 16) | (w as isize / 2)
        );
    }
}

struct MockKeeperActions {
    probes: VecDeque<String>,
    terminated: Vec<String>,
    launched: Vec<String>,
    fail_launch: bool,
}

impl Actions for MockKeeperActions {
    fn check(&mut self, _: &Dependency) -> String {
        self.probes.pop_front().unwrap_or_else(|| "ok".into())
    }
    fn learn(&mut self, _: &Dependency, _: &Connection, _: f64) -> Result<(), String> {
        Ok(())
    }
    fn terminate_hung(&mut self, d: &Dependency) -> Result<(), String> {
        self.terminated.push(d.name.to_owned());
        Ok(())
    }
    fn launch(
        &mut self,
        d: &Dependency,
        _: &Settings,
        _: &Connection,
    ) -> Result<(String, u32), String> {
        self.launched.push(d.name.to_owned());
        if self.fail_launch {
            return Err("simulated launch failure".into());
        }
        Ok(("mock-launch".into(), 4242))
    }
}

struct MockHost;
impl Host for MockHost {
    fn wecom_window_present(&self) -> Option<bool> {
        Some(false)
    }
    fn original_text(&mut self, path: &std::path::Path) -> Result<String, String> {
        assert!(path.is_file());
        assert!(path.parent().unwrap().ends_with("originals"));
        Ok("合成题图识别文字".into())
    }
    fn execute(
        &mut self,
        _: HostOperation,
        _: &Settings,
        _: &Connection,
        _: &Value,
    ) -> Result<Value, ApiError> {
        Ok(json!({"ok": true}))
    }
    fn frame(&mut self, _: &Settings, _: Option<&str>) -> Result<Vec<u8>, ApiError> {
        Ok(vec![])
    }
    fn fetch_balance(&mut self, _: &str) -> Result<HttpBalance, String> {
        Ok(HttpBalance {
            status: 200,
            data: br#"{"is_available":true,"balance_infos":[]}"#.to_vec(),
        })
    }
}

struct PhotoFixture {
    home: tempfile::TempDir,
    app: Workbench,
    db: Store,
    rt: Runtime<'static>,
}

impl PhotoFixture {
    fn new(status: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join("fixture-cache");
        fs::create_dir(&cache).unwrap();
        let mut app = Workbench::open(home.path(), home.path()).unwrap();
        app.settings.values["wecom_cache_root"] = json!(cache);
        let db = Store::open(&home.path().join("autopilot.db")).unwrap();
        db.connection().execute(
            "INSERT INTO questions(id,group_name,student,status,created_at,kind,answer,plan,grading,ack_state,ack_at,updated_at)
             VALUES(1,'合成群','甲',?,'2026-01-01T00:00:00Z','阅读理解','原讲解','[]','{}','SENT',90,100)", [status]
        ).unwrap();
        db.connection().execute("INSERT INTO messages(question_id,group_name,sender,side,role,kind,text,seen_at)
            VALUES(1,'合成群','甲','left','student','text','请说明蓝色圈出的选项','2026-01-01T00:00:00Z')", []).unwrap();
        let rt = Runtime {
            moment: "2026-01-07T08:00:00Z".parse().unwrap(),
            pid: 1,
            started_at: "",
            worker_alive: true,
            worker_restarts: 0,
            health: &Value::Null,
        };
        Self { home, app, db, rt }
    }
    fn cache(&self) -> std::path::PathBuf {
        self.home.path().join("fixture-cache")
    }
    fn photo(&self, name: &str, color: u8, width: u32, hours: i64, jpeg: bool) -> String {
        use sha2::{Digest, Sha256};
        let path = self.cache().join(name);
        image::RgbImage::from_pixel(width, width, image::Rgb([color, 90, 190]))
            .save_with_format(
                &path,
                if jpeg {
                    image::ImageFormat::Jpeg
                } else {
                    image::ImageFormat::Png
                },
            )
            .unwrap();
        let at: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified((at + chrono::Duration::hours(hours)).into())
            .unwrap();
        format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
    }
    fn original(&self, hours: i64) -> String {
        let hash = self.photo("existing.dat", 37, 120, hours, false);
        let original = answer_autopilot::originals::retain_original(
            &self.cache().join("existing.dat"),
            self.home.path(),
        )
        .unwrap();
        self.db.connection().execute("INSERT INTO messages(question_id,group_name,sender,side,role,kind,text,image_path,seen_at)
            VALUES(1,'合成群','甲','left','student','image','原页的合成背景文字',?,'2026-01-01T00:00:00Z')",[original.to_str().unwrap()]).unwrap();
        hash
    }
    fn get(&mut self, target: &str) -> Result<answer_autopilot::workbench_router::Reply, ApiError> {
        self.app
            .get(target, &json!({"id":"local"}), &self.rt, &mut MockHost)
    }
    fn add(&mut self, photos: Value) -> Result<Value, ApiError> {
        self.app
            .post(
                "/api/question/action",
                &json!({"id":1,"action":"add_photos","photos":photos}),
                &json!({"id":"local"}),
                &self.rt,
                &mut MockHost,
            )
            .map(|r| serde_json::from_slice(&r.bytes).unwrap())
    }
    fn list(&mut self) -> Vec<Value> {
        let bytes = self
            .get("/api/question/photo-candidates?id=1")
            .unwrap()
            .bytes;
        serde_json::from_slice::<Value>(&bytes).unwrap()["items"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn row(&self, id: i64) -> Value {
        answer_autopilot::store::rows(
            self.db.connection(),
            "SELECT * FROM questions WHERE id=?",
            [id],
        )
        .unwrap()
        .pop()
        .unwrap()
    }
}

#[test]
fn fs_ticket_058_cache_window() {
    let mut f = PhotoFixture::new("READY");
    let fallback = f.photo("old.bin", 20, 60, -3, false);
    let end = f.photo("end.bin", 22, 60, 1, false);
    f.photo("outside.bin", 24, 60, 2, false);
    let small = f.photo("small.bin", 175, 40, 12, false);
    let big = f.photo("big.bin", 175, 400, 18, true);
    f.photo("copy.dat", 175, 40, 13, false);
    assert_eq!(
        f.list()
            .iter()
            .map(|v| v["sha256"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [end, fallback]
    );
    let old = f.original(15);
    let fake = f.cache().join("fake.jpg");
    fs::write(&fake, b"not an image").unwrap();
    fs::File::options()
        .write(true)
        .open(fake)
        .unwrap()
        .set_modified(
            "2026-01-01T15:00:00Z"
                .parse::<DateTime<Utc>>()
                .unwrap()
                .into(),
        )
        .unwrap();
    let oversized = f.cache().join("huge.png");
    fs::copy(f.cache().join("small.bin"), &oversized).unwrap();
    let oversized = fs::File::options().write(true).open(oversized).unwrap();
    oversized.set_len(20 * 1024 * 1024 + 1).unwrap();
    oversized
        .set_modified(
            "2026-01-01T15:00:00Z"
                .parse::<DateTime<Utc>>()
                .unwrap()
                .into(),
        )
        .unwrap();
    let items = f.list();
    assert_eq!(items.len(), 2);
    assert_eq!(
        (&items[0]["sha256"], &items[1]["sha256"]),
        (&json!(big), &json!(small))
    );
    assert_eq!(items[0]["width"], 400);
    assert_eq!(items[1]["height"], 40);
    assert_eq!(
        items[1]["saved_at"],
        "2026-01-01T13:00:00Z"
            .parse::<DateTime<Utc>>()
            .unwrap()
            .timestamp()
    );
    assert!(items.iter().all(|v| v["size"].as_u64().unwrap() > 0
        && v["size_variant"] == true
        && v.get("path").is_none()));
    let thumb = |h: &str| format!("/api/question/photo-thumbnail?id=1&sha256={h}");
    let reply = f.get(&thumb(&big)).unwrap();
    assert_eq!(reply.mime, "image/jpeg");
    assert_eq!(image::load_from_memory(&reply.bytes).unwrap().width(), 256);
    assert_eq!(f.get(&thumb(&old)).err().unwrap().status, 404);
    let preview_dir = f.home.path().join("photo-previews");
    fs::create_dir(&preview_dir).unwrap();
    let preview = preview_dir.join("legacy.png");
    fs::copy(f.cache().join("existing.dat"), &preview).unwrap();
    f.db.connection()
        .execute(
            "UPDATE messages SET image_path=? WHERE kind='image'",
            [preview.to_str().unwrap()],
        )
        .unwrap();
    assert_eq!(f.list(), items);

    let mut f = PhotoFixture::new("READY");
    let first = f.photo("first", 11, 80, -2, false);
    let earlier = f.photo("earlier", 44, 40, -4, true);
    assert_eq!(f.list().len(), 1);
    f.add(json!([first])).unwrap();
    assert_eq!(f.list()[0]["sha256"], earlier);
}

#[test]
fn fs_infra_018_cache_boundary() {
    let mut f = PhotoFixture::new("READY");
    let valid = f.photo("ok", 100, 60, 0, false);
    let outside = f.photo("outside.png", 25, 160, 0, false);
    let other = f.home.path().join("outside");
    fs::create_dir(&other).unwrap();
    fs::rename(f.cache().join("outside.png"), other.join("private.png")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, f.cache().join("linked")).unwrap();
    assert_eq!(f.list().len(), 1);
    for h in ["../outside/private.png", &outside] {
        assert!(
            f.get(&format!("/api/question/photo-thumbnail?id=1&sha256={h}"))
                .is_err()
        );
        assert!(f.add(json!([valid, h])).is_err());
    }
    assert!(
        f.get("/api/question/photo-candidates?id=1&path=..")
            .is_err()
    );
    assert!(f.db.get("deadline_from:1").unwrap().is_none());
    assert!(!f.home.path().join("originals").exists());
    assert_eq!(f.row(1)["answer"], "原讲解");
    use sha2::{Digest, Sha256};
    let cookie = "fixture-phone";
    let key = format!("{:x}", Sha256::digest(cookie));
    f.db.put(
        "remote:devices",
        &json!({key:{"id":"phone","last_seen":f.rt.moment.timestamp()}}),
    )
    .unwrap();
    let action =
        json!({"action":"add_photos","id":1,"photos":[valid],"device":{"id":"local"}}).to_string();
    let size = action.len().to_string();
    for (method, path) in [
        ("GET", "/api/question/photo-candidates?id=1"),
        ("GET", "/api/question/photo-thumbnail?id=1"),
        ("POST", "/api/question/action"),
    ] {
        let request = LocalRequest {
            method,
            target: path,
            port: 8771,
            headers: vec![
                ("Host", "fixture:8771"),
                ("Cookie", "ap_device=fixture-phone"),
                ("Content-Length", &size),
            ],
        };
        let err = lan::dispatch(
            &mut f.app,
            &request,
            &mut action.as_bytes(),
            &f.rt,
            &mut MockHost,
        )
        .err()
        .unwrap();
        assert_eq!(err.status, 403);
    }
}

#[test]
fn fs_read_065_workbench_photo_keeps_chat_boundary_and_real_resend() {
    use answer_autopilot::{
        cursor::{journal, reader_data::save_boundary},
        intake::{StudentMessage, record_student},
    };
    let group = "合成群";
    let key = format!("read_boundary:{group}");
    let at = "2026-01-07T08:00:00Z";
    let shown = [json!({"side":"left","kind":"text","sender":"甲",
        "fingerprint":"synthetic","text":"请说明蓝色圈出的选项"})];
    for (status, target) in [("READY", 1), ("SENT", 2)] {
        let mut f = PhotoFixture::new(status);
        let save = |s: &mut Store| {
            save_boundary(s.connection_mut(), group, &shown, at, "screen", false).unwrap();
            s.get(&key).unwrap().unwrap()["last_id"].as_i64().unwrap()
        };
        assert_eq!(save(&mut f.db), 1);
        let hash = f.photo("attached.png", 180, 96, 0, false);
        assert_eq!(f.add(json!([hash])).unwrap()["new_id"], target);
        assert_eq!(save(&mut f.db), 1);
        let file = f.home.path().join("autopilot.db");
        let reader =
            Connection::open_with_flags(&file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let latest = || {
            reader
                .query_row(
                    "SELECT MAX(id) FROM screen_messages WHERE group_name=? AND role='student'",
                    [group],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
        };
        assert_eq!(latest(), 1);
        let (path, seen): (String, String) =
            f.db.connection()
                .query_row(
                    "SELECT image_path,seen_at FROM messages WHERE id=2",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
        // The delivery fence includes the attachment, even though the cursor does not.
        let intent = journal::Intent {
            kind: "ack",
            text: "收到",
            before: &Value::Null,
            posted: false,
            retry_draft: None,
            freeze: None,
            epoch: 1.,
            iso: at,
        };
        let row = f.row(target);
        let pending = journal::prepare(f.db.connection_mut(), &row, &intent)
            .unwrap()
            .unwrap();
        assert_eq!(pending["reader_after_id"], 2);
        // Re-open a simulated pre-fix store. Recover only the named, timed import.
        f.db.connection()
            .execute("DELETE FROM kv WHERE key='cache_photo_part:2'", [])
            .unwrap();
        f.db = Store::open(&file).unwrap();
        assert_eq!(save(&mut f.db), 1);
        let msg = StudentMessage {
            group,
            sender: "甲",
            kind: "image",
            text: "真正发来的同图",
            image_path: Some(&path),
            fingerprint: "samephoto",
            quoted_json: None,
        };
        let (qid, mid) = record_student(f.db.connection_mut(), &msg, false, 2., &seen).unwrap();
        assert_eq!((qid, mid), (target, 3));
        assert_eq!(save(&mut f.db), 3);
        // A second real observation in the very same batch is still deduplicated.
        record_student(f.db.connection_mut(), &msg, false, 2., &seen).unwrap();
        assert_eq!(save(&mut f.db), 3);
        // If the first event has expired, a later import event at the time of the
        // real resend must not be used to reassign a digest to a different row.
        f.db.connection()
            .execute(
                "UPDATE messages SET seen_at='2025-12-31T18:00:00Z' WHERE id=2",
                [],
            )
            .unwrap();
        f.db = Store::open(&file).unwrap();
        assert_eq!(latest(), 3);
        // For ambiguous old captures, never hide either copy by its shared digest.
        f.db.connection()
            .execute("DELETE FROM kv WHERE key='cache_photo_part:2'", [])
            .unwrap();
        f.db = Store::open(&file).unwrap();
        assert_eq!(
            f.db.connection()
                .query_row(
                    "SELECT count(*) FROM screen_messages WHERE kind='image' AND role='student'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            2
        );
    }
}

#[test]
fn fs_ticket_059_cache_merge() {
    let mut f = PhotoFixture::new("ANSWERED");
    let old = f.original(0);
    let hash = f.photo("missing", 200, 90, 0, true);
    let pending = json!({"kind":"ack","phase":"submitting"});
    f.db.put("delivery_pending:1", &pending).unwrap();
    assert_eq!(
        f.add(json!([old, hash, hash])).unwrap(),
        json!({"new_id":1,"added":1})
    );
    let q = f.row(1);
    assert_eq!(q["status"], "READY");
    for field in ["answer", "plan", "kind", "grading"] {
        assert!(q[field].is_null());
    }
    assert_eq!(
        f.db.get("deadline_from:1").unwrap(),
        Some(json!(f.rt.moment.timestamp() as f64))
    );
    assert_eq!(f.db.get("delivery_pending:1").unwrap(), Some(pending));
    let part = answer_autopilot::store::rows(
        f.db.connection(),
        "SELECT * FROM messages WHERE question_id=1 ORDER BY id DESC LIMIT 1",
        [],
    )
    .unwrap()
    .pop()
    .unwrap();
    for (field, value) in [
        ("sender", "甲"),
        ("side", "left"),
        ("role", "student"),
        ("kind", "image"),
        ("text", "合成题图识别文字"),
    ] {
        assert_eq!(part[field], value);
    }
    assert_eq!(
        fs::read(part["image_path"].as_str().unwrap()).unwrap(),
        fs::read(f.cache().join("missing")).unwrap()
    );
    assert_eq!(f.add(json!([hash])).unwrap()["added"], 0);
    assert_eq!(
        f.db.connection()
            .query_row(
                "SELECT count(*) FROM messages WHERE kind='image'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
}

#[test]
fn fs_ticket_060_cache_makeup() {
    for (state, segments) in [("SENT", 3), ("SENDING", 0), ("SKIPPED", 1)] {
        let mut f = PhotoFixture::new(state);
        f.db.connection()
            .execute(
                "UPDATE questions SET sent_segments=? WHERE id=1",
                [segments],
            )
            .unwrap();
        f.original(0);
        let hash = f.photo("extra.png", 130, 88, 0, false);
        let source = f.row(1);
        let added = f.add(json!([hash])).unwrap();
        assert_eq!(added, json!({"new_id":2,"added":1}));
        assert_eq!(f.row(1), source);
        let q = f.row(2);
        for (field, value) in [
            ("status", "READY"),
            ("ack_state", "SENT"),
            ("group_name", "合成群"),
            ("student", "甲"),
        ] {
            assert_eq!(q[field], value);
        }
        assert_eq!(q["ack_at"], source["ack_at"]);
        assert!(f.db.get("deadline_from:2").unwrap().is_some());
        let evidence =
            answer_autopilot::question_context::before_photo_reviews(&f.db, &q, "老师", 1500)
                .unwrap();
        assert_eq!(evidence.plan["source_question_ids"], json!([1]));
        assert_eq!(evidence.plan["photo_makeup_of"], 1);
        assert_eq!(evidence.catalog.len(), 1);
        assert_eq!(evidence.catalog[0]["question_id"], 2);
        let payload = json!({"id":2,"image_catalog":evidence.catalog,"parts":evidence.parts,"history":evidence.history,"context_plan":evidence.plan});
        let prompt = answer_autopilot::materials::material(&payload, None, &Value::Null).unwrap();
        for text in [
            "请说明蓝色圈出的选项",
            "原页的合成背景文字",
            "只讲本单新增照片",
            "合成题图识别文字",
        ] {
            assert!(prompt.contains(text), "{text}");
        }
        fs::remove_file(f.cache().join("extra.png")).unwrap();
        assert_eq!(f.add(json!([hash])).unwrap(), json!({"new_id":2,"added":0}));
        assert_eq!(
            f.db.connection()
                .query_row(
                    "SELECT count(*) FROM messages WHERE question_id=2",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            f.db.connection()
                .query_row("SELECT count(*) FROM questions", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
}

#[test]
fn fs_infra_001_keeper_restarts_down_and_three_strike_hung_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut cfg = Settings::load(dir.path());
    cfg.values["keep_services"] = json!(true);
    cfg.values["zyb_enabled"] = json!(false);
    cfg.values["local_intent_enabled"] = json!(true);
    cfg.values["local_model_url"] = json!("http://127.0.0.1:11434");

    let mut keeper = Keeper::default();
    let mut actions = MockKeeperActions {
        probes: VecDeque::from([
            "ok".into(),
            "hung".into(),
            "hung".into(),
            "hung".into(),
            "ok".into(),
        ]),
        terminated: vec![],
        launched: vec![],
        fail_launch: false,
    };

    for step in 0..5 {
        keeper
            .tick(
                &cfg,
                store.connection(),
                1000.0 + step as f64 * 30.0,
                &mut actions,
            )
            .unwrap();
    }
    assert_eq!(actions.terminated, vec!["ollama"]);
    assert_eq!(actions.launched, vec!["ollama"]);
}

#[test]
fn fs_infra_002_mail_alerts_redact_student_pii_and_suppress_hourly_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut cfg = Settings::load(dir.path());
    cfg.values["groups"] = json!(["测试"]);
    cfg.values["mail_notice_enabled"] = json!(true);
    cfg.values["mail_address"] = json!("ops@example.com");
    cfg.values["mail_smtp_host"] = json!("smtp.example.com");
    cfg.values["mail_smtp_port"] = json!(465);
    fs::write(dir.path().join("mail.key"), "synthetic-app-password").unwrap();

    // Seed a synthetic student & ticket so Privacy::new collects the student name.
    store
        .connection()
        .execute(
            "INSERT INTO questions(id,group_name,student,status,created_at,updated_at) VALUES(55,'测试','张测试同学','FAILED','2026-12-01T10:00:00+09:00',1000.0)",
            [],
        )
        .unwrap();

    // First tick initializes cursor without mailing old events (use realistic epoch > 3600s).
    let base_epoch = 1_796_000_000.0;
    let mut sent = Vec::<(String, String)>::new();
    let mut deliver = |_: &Settings, subject: &str, body: &str| -> Result<(), String> {
        sent.push((subject.to_owned(), body.to_owned()));
        Ok(())
    };
    assert_eq!(
        mail::tick(
            &cfg,
            store.connection_mut(),
            base_epoch,
            &mut deliver,
            "test-build"
        )
        .unwrap(),
        0
    );

    // Insert two identical ERROR events with PII (student name, phone number, other group, quoted student text).
    for offset in [10, 15] {
        store
            .connection()
            .execute(
                "INSERT INTO events(at,level,text,question_id,group_name) VALUES(?,'ERROR',?,55,'测试')",
                rusqlite::params![
                    format!("2026-12-01T10:00:{offset:02}+09:00"),
                    "题目 #55 已标记失败：张测试同学（这是学生原话…）手机号13800138000 GROUP_NOT_FOUND:私人好友群"
                ],
            )
            .unwrap();
    }

    // Queue at base_epoch+20, settle & deliver after 30s at base_epoch+60.
    assert_eq!(
        mail::tick(
            &cfg,
            store.connection_mut(),
            base_epoch + 20.0,
            &mut deliver,
            "test-build"
        )
        .unwrap(),
        0
    );
    let delivered = mail::tick(
        &cfg,
        store.connection_mut(),
        base_epoch + 60.0,
        &mut deliver,
        "test-build",
    )
    .unwrap();
    assert_eq!(
        delivered, 1,
        "duplicate category+question within 1 hour must be suppressed"
    );
    assert_eq!(sent.len(), 1);
    let body = &sent[0].1;
    assert!(
        !body.contains("张测试同学"),
        "student name leaked into alert mail: {body}"
    );
    assert!(
        !body.contains("13800138000"),
        "phone number leaked into alert mail: {body}"
    );
    assert!(
        !body.contains("私人好友群"),
        "unconfigured chat title leaked: {body}"
    );
    assert!(
        !body.contains("这是学生原话"),
        "quoted student text leaked: {body}"
    );
    assert!(body.contains("某学生"));
}

#[test]
fn fs_infra_020_small_chat_window_alerts_and_recovers() {
    use answer_autopilot::{cursor::window_size::observe, store::rows};
    let home = tempfile::tempdir().unwrap();
    let mut cfg = Settings::load(home.path());
    let mut store = Store::open(&home.path().join("test.db")).unwrap();
    assert_eq!(cfg.min_chat_size(), (1000, 700));
    cfg.values["mail_notice_enabled"] = true.into();
    cfg.values["mail_address"] = "ops@example.com".into();
    cfg.values["mail_smtp_host"] = "smtp.example.com".into();
    cfg.values["mail_smtp_port"] = 465.into();
    fs::write(home.path().join("mail.key"), "synthetic-password").unwrap();
    let base = 1_796_000_000.;
    let mut sent = Vec::new();
    let mut deliver = |_: &Settings, subject: &str, body: &str| {
        sent.push((subject.to_owned(), body.to_owned()));
        Ok(())
    };
    assert_eq!(
        mail::tick(&cfg, store.connection_mut(), base, &mut deliver, "test").unwrap(),
        0
    );
    let at = "2026-12-01T12:00:00+09:00";
    for offset in [10., 20., 3609.] {
        observe(
            store.connection(),
            (650, 832),
            cfg.min_chat_size(),
            at,
            base + offset,
        )
        .unwrap();
    }
    let events = |db: &Connection| {
        rows(
            db,
            "SELECT level,text FROM events WHERE text LIKE '企业微信窗口%' ORDER BY id",
            [],
        )
        .unwrap()
    };
    assert_eq!(
        events(store.connection()),
        vec![
            json!({"level":"WARN","text":"企业微信窗口太小（聊天区 650×832），长消息会读不全，请把窗口最大化"})
        ]
    );
    assert_eq!(
        mail::tick(
            &cfg,
            store.connection_mut(),
            base + 20.,
            &mut deliver,
            "test"
        )
        .unwrap(),
        0
    );
    assert_eq!(
        mail::tick(
            &cfg,
            store.connection_mut(),
            base + 60.,
            &mut deliver,
            "test"
        )
        .unwrap(),
        1
    );
    assert_eq!(sent.len(), 1);
    assert!(sent[0].0.contains("企业微信窗口太小"));
    assert!(sent[0].1.contains("最大化"));
    observe(
        store.connection(),
        (650, 832),
        cfg.min_chat_size(),
        at,
        base + 3610.,
    )
    .unwrap();
    observe(
        store.connection(),
        (1550, 1024),
        cfg.min_chat_size(),
        at,
        base + 3611.,
    )
    .unwrap();
    observe(
        store.connection(),
        (1550, 1024),
        cfg.min_chat_size(),
        at,
        base + 3612.,
    )
    .unwrap();
    assert_eq!(
        events(store.connection())
            .iter()
            .map(|e| e["level"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["WARN", "WARN", "INFO"]
    );
    let changes = json!({"min_chat_width":600,"min_chat_height":800});
    cfg.save(changes.as_object().unwrap()).unwrap();
    let cfg = Settings::load(home.path());
    assert_eq!(cfg.min_chat_size(), (600, 800));
    observe(
        store.connection(),
        (650, 832),
        cfg.min_chat_size(),
        at,
        base + 3613.,
    )
    .unwrap();
    assert_eq!(events(store.connection()).len(), 3);
    observe(
        store.connection(),
        (650, 799),
        cfg.min_chat_size(),
        at,
        base + 3614.,
    )
    .unwrap();
    assert_eq!(events(store.connection()).last().unwrap()["level"], "WARN");
}

#[test]
fn fs_infra_003_legacy_sqlite_migration_and_corrupt_config_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("autopilot.db");

    // Create a minimal legacy schema missing newer columns (quote, answer_messages, grading, events.question_id).
    {
        let raw = Connection::open(&db_path).unwrap();
        raw.execute_batch(
            "CREATE TABLE groups(name TEXT PRIMARY KEY, enabled INTEGER NOT NULL DEFAULT 0, initialized INTEGER NOT NULL DEFAULT 0, last_ok_at TEXT, last_error TEXT, error_count INTEGER NOT NULL DEFAULT 0, retry_at REAL NOT NULL DEFAULT 0);
             CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, group_name TEXT NOT NULL, side TEXT, sender TEXT, kind TEXT, fingerprint TEXT, text TEXT, image_path TEXT, role TEXT, question_id INTEGER, seen_at TEXT);
             CREATE TABLE questions(id INTEGER PRIMARY KEY AUTOINCREMENT, group_name TEXT NOT NULL, student TEXT NOT NULL, status TEXT NOT NULL, created_at TEXT, updated_at REAL, kind TEXT, targets TEXT, reason TEXT, answer TEXT, ack_state TEXT NOT NULL DEFAULT 'PENDING', attempts INTEGER NOT NULL DEFAULT 0, next_try_at REAL NOT NULL DEFAULT 0, last_error TEXT, sent_at TEXT, send_started_at TEXT);
             CREATE TABLE kv(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT, level TEXT, text TEXT);",
        )
        .unwrap();
    }

    // Store::open must automatically migrate missing columns & preserve WAL mode.
    let store = Store::open(&db_path).unwrap();
    let mode: String = store
        .connection()
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    store
        .connection()
        .execute(
            "INSERT INTO questions(group_name,student,status,answer_messages,grading) VALUES('测试','学生甲','SENT','[\"ok\"]','{}')",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO messages(group_name,side,sender,kind,text,quote) VALUES('测试','left','学生甲','text','hi','{}')",
            [],
        )
        .unwrap();

    // Corrupt config.json must fall back safely to built-in defaults instead of panicking.
    fs::write(dir.path().join("config.json"), "{broken json!!!").unwrap();
    let recovered = Settings::load(dir.path());
    assert_eq!(recovered.values["web_port"], 8770);
    assert_eq!(recovered.values["test_group"], "测试");
}

#[test]
fn fs_infra_004_workbench_local_api_and_lan_sensitive_route_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../helpdesk/autopilot");
    let mut app = Workbench::open(dir.path(), &bundle).unwrap();
    let health = json!({"heartbeat_age":7});
    let rt = Runtime {
        moment: DateTime::parse_from_rfc3339("2026-12-01T12:00:00+09:00")
            .unwrap()
            .with_timezone(&Utc),
        pid: 1234,
        started_at: "2026-12-01T11:00:00+09:00",
        worker_alive: true,
        worker_restarts: 0,
        health: &health,
    };
    let mut host = MockHost;

    // Local GET /api/overview succeeds with valid JSON.
    let req = LocalRequest {
        method: "GET",
        target: "/api/overview",
        port: 8770,
        headers: vec![("Host", "127.0.0.1:8770")],
    };
    let reply = http::dispatch(&mut app, &req, &mut io::empty(), &rt, &mut host).unwrap();
    assert_eq!(reply.status, 200);
    let body: Value = serde_json::from_slice(&reply.bytes).unwrap();
    assert_eq!(body["service"]["worker_alive"], true);
    assert_eq!(body["service"]["heartbeat_age"], 7);
    assert!(body.get("intake_probe").is_none());
    let target = "/api/overview?check_intake=1";
    for (id, local) in [("local", true), ("remote-device", false)] {
        let reply = app.get(target, &json!({"id": id}), &rt, &mut host).unwrap();
        let body: Value = serde_json::from_slice(&reply.bytes).unwrap();
        assert_eq!(body.get("intake_probe").is_some(), local);
        if local {
            assert_eq!(body["intake_probe"]["window_present"], false);
            assert!(body["intake_probe"]["poll_seconds"].is_number());
        }
    }
    // In a standalone snapshot a file written after the simulated clock
    // change cannot show a negative interval.
    fs::write(dir.path().join("heartbeat"), b"synthetic").unwrap();
    let standalone = Runtime {
        moment: DateTime::from_timestamp(1, 0).unwrap(),
        health: &Value::Null,
        ..rt
    };
    let reply = http::dispatch(&mut app, &req, &mut io::empty(), &standalone, &mut host).unwrap();
    let body: Value = serde_json::from_slice(&reply.bytes).unwrap();
    assert_eq!(body["service"]["heartbeat_age"], 0);
    let no_tick = Runtime {
        worker_alive: false,
        health: &json!({"heartbeat_age":null}),
        ..rt
    };
    let reply = http::dispatch(&mut app, &req, &mut io::empty(), &no_tick, &mut host).unwrap();
    let body: Value = serde_json::from_slice(&reply.bytes).unwrap();
    assert!(body["service"]["heartbeat_age"].is_null());

    // Non-local Host header must be rejected on local listener.
    let evil = LocalRequest {
        method: "GET",
        target: "/api/overview",
        port: 8770,
        headers: vec![("Host", "evil.example:8770")],
    };
    assert_eq!(
        http::dispatch(&mut app, &evil, &mut io::empty(), &rt, &mut host)
            .err()
            .unwrap()
            .status,
        403
    );

    // LAN client attempting sensitive routes (/api/key, /api/service/stop) is strictly blocked (403).
    for blocked in ["/api/key", "/api/service/stop", "/api/remote/pair-code"] {
        let lan_req = LocalRequest {
            method: "POST",
            target: blocked,
            port: 8771,
            headers: vec![("Host", "192.168.1.5:8771")],
        };
        let err = lan::dispatch(&mut app, &lan_req, &mut io::empty(), &rt, &mut host)
            .err()
            .unwrap();
        assert_eq!(err.status, 403, "expected 403 for LAN route {blocked}");
    }
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_infra_041_disconnected_phone_after_clock_rollback_holds_for_one_heartbeat_timeout() {
    use answer_autopilot::cursor::kernel::paused;
    use answer_autopilot::overview::remote_state;

    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let original =
        json!({"device":"a","name":"fixture","since":9910., "input":9950., "seen":10000.});
    let key = "remote:takeover";
    store.put(key, &original).unwrap();
    store.put("paused", &json!(true)).unwrap();
    assert_eq!(
        paused(store.connection_mut(), 6400.).unwrap(),
        Some("已暂停")
    );
    assert_eq!(store.get(key).unwrap(), Some(original.clone()));
    store.put("paused", &json!(false)).unwrap();
    let view = remote_state(store.connection(), "a", 6400.).unwrap();
    assert_eq!(view["holder"]["mine"], true);
    assert_eq!(
        store.get(key).unwrap(),
        Some(original.clone()),
        "read-only view"
    );
    assert!(paused(store.connection_mut(), 6400.).unwrap().is_some());
    assert!(paused(store.connection_mut(), 6445.).unwrap().is_some());
    assert!(paused(store.connection_mut(), 6445.1).unwrap().is_none());
    assert!(store.get(key).unwrap().is_none());
    assert_eq!(view["holder"]["idle_left"], 130);
    assert_eq!(store.get("paused").unwrap(), Some(json!(false)));
}

#[test]
fn fs_infra_075_performance_check_is_durable_and_restores_manual_pause() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    let rt = Runtime {
        moment: DateTime::from_timestamp(10000, 0).unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    let act = |app: &mut Workbench, path: &str, body: Value| {
        app.post(
            path,
            &body,
            &json!({"id":"fixture","name":"device"}),
            &rt,
            &mut MockHost,
        )
        .map(|reply| serde_json::from_slice::<Value>(&reply.bytes).unwrap())
    };
    let route = "/api/performance-check";
    assert!(act(&mut app, route, json!({})).is_err());
    let mut last_id = Value::Null;
    for was_paused in [false, true] {
        store.put("paused", &json!(was_paused)).unwrap();
        let groups = store.groups().unwrap();
        let started = act(&mut app, route, json!({"enabled":true})).unwrap();
        assert_eq!(started["paused"], true);
        let state = &started["performance_check"];
        assert_eq!(state["was_paused"], was_paused);
        assert_eq!(state["ready"], false);
        assert_ne!(state["id"], last_id);
        let again = act(&mut app, route, json!({"enabled":true})).unwrap();
        assert_eq!(again["performance_check"], *state);
        drop(app);
        app = Workbench::open(dir.path(), dir.path()).unwrap();
        assert!(act(&mut app, route, json!({"enabled":false,"id":last_id})).is_err());
        assert!(act(&mut app, "/api/pause", json!({"paused":false})).is_err());
        assert!(act(&mut app, "/api/pause", json!({"paused":true})).is_err());
        assert!(
            answer_autopilot::workbench_router::performance::manual(
                store.connection_mut(),
                false,
                None
            )
            .is_err()
        );
        assert_eq!(store.get("paused").unwrap(), Some(json!(true)));
        assert_eq!(store.groups().unwrap(), groups);
        let finished = act(&mut app, route, json!({"enabled":false,"id":state["id"]})).unwrap();
        assert_eq!(finished["paused"], was_paused);
        assert!(finished["performance_check"].is_null());
        let replay = act(&mut app, route, json!({"enabled":false,"id":state["id"]})).unwrap();
        assert_eq!(replay["paused"], was_paused);
        assert_eq!(store.groups().unwrap(), groups);
        last_id = state["id"].clone();
    }
}

#[cfg(all(windows, feature = "native-ocr"))]
#[test]
fn fs_infra_076_performance_check_allows_phone_only_after_actual_yield() {
    use answer_autopilot::cursor::kernel::paused;
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    let rt = Runtime {
        moment: DateTime::from_timestamp(10000, 0).unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    let mut post = |path: &str, body: Value| {
        app.post(
            path,
            &body,
            &json!({"id":"fixture","name":"device"}),
            &rt,
            &mut MockHost,
        )
    };
    let started = post("/api/performance-check", json!({"enabled":true})).unwrap();
    let state = serde_json::from_slice::<Value>(&started.bytes).unwrap();
    post("/api/remote/take", json!({})).unwrap();
    assert!(post("/api/remote/input", json!({})).is_err());
    let reason = paused(store.connection_mut(), 10001.).unwrap().unwrap();
    assert!(reason.contains("绩效核对"));
    store
        .put(
            "activity:window",
            &json!({"what":reason,"check_id":state["performance_check"]["id"]}),
        )
        .unwrap();
    post("/api/remote/input", json!({})).unwrap();
    post("/api/remote/release", json!({})).unwrap();
    assert_eq!(
        paused(store.connection_mut(), 10500.).unwrap(),
        Some(reason)
    );
    let finished = post(
        "/api/performance-check",
        json!({"enabled":false,"id":state["performance_check"]["id"]}),
    )
    .unwrap();
    assert!(
        serde_json::from_slice::<Value>(&finished.bytes).unwrap()["performance_check"].is_null()
    );
    assert!(paused(store.connection_mut(), 10500.).unwrap().is_none());
}

#[test]
fn fs_infra_042_phone_heartbeat_across_clock_change_preserves_owner_and_idle_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let key = "remote:takeover";
    let health = json!({});
    let post = |app: &mut Workbench, path: &str, who: &str, seconds: i64| {
        let rt = Runtime {
            moment: DateTime::from_timestamp(seconds, 0).unwrap(),
            pid: 1,
            started_at: "",
            worker_alive: true,
            worker_restarts: 0,
            health: &health,
        };
        app.post(
            path,
            &json!({}),
            &json!({"id":who,"name":"fixture"}),
            &rt,
            &mut MockHost,
        )
    };
    let state =
        |when| answer_autopilot::overview::remote_state(store.connection(), "a", when).unwrap();
    for (since, input, limit) in [(9800., 9850., 30.), (8210., 10000., 10.)] {
        store
            .put(
                key,
                &json!({"device":"a","name":"fixture","since":since,"input":input,"seen":10000.}),
            )
            .unwrap();
        assert!(post(&mut app, "/api/remote/take", "b", 6400).is_err());
        post(&mut app, "/api/remote/heartbeat", "a", 6400).unwrap();
        assert_eq!(state(6400. + limit)["holder"]["mine"], true);
        assert!(state(6400. + limit + 0.01)["holder"].is_null());
    }
    post(&mut app, "/api/remote/release", "a", 6500).unwrap();
    let take = post(&mut app, "/api/remote/take", "a", 6500).unwrap();
    let first = store.get(key).unwrap().unwrap()["lease_id"].clone();
    assert!(first.is_string());
    assert!(!String::from_utf8(take.bytes).unwrap().contains("lease_id"));
    post(&mut app, "/api/remote/heartbeat", "a", 6500).unwrap();
    post(&mut app, "/api/remote/take", "a", 6500).unwrap();
    assert_eq!(store.get(key).unwrap().unwrap()["lease_id"], first);
    post(&mut app, "/api/remote/release", "a", 6500).unwrap();
    post(&mut app, "/api/remote/take", "a", 6500).unwrap();
    assert_ne!(store.get(key).unwrap().unwrap()["lease_id"], first);
}

#[test]
fn fs_infra_044_stale_phone_input_cannot_operate_after_handoff() {
    struct ClockHost {
        store: Store,
        handoff: std::cell::Cell<Option<u8>>,
        actions: usize,
    }
    impl Host for ClockHost {
        fn remote_now(&self, _: f64) -> f64 {
            // Only the second clock query follows the commit. Simulate another
            // device acquiring the lease between renewal and input.
            if self.handoff.get() == Some(1) {
                self.handoff.set(Some(0));
            } else if self.handoff.get() == Some(0) {
                self.store
                    .put(
                        "remote:takeover",
                        &json!({
                            "device":"b","name":"other","since":6402.,"input":6402.,"seen":6402.,
                            "lease_id":"new-lease"
                        }),
                    )
                    .unwrap();
                self.handoff.set(None);
            }
            6402.
        }
        fn execute(
            &mut self,
            op: HostOperation,
            _: &Settings,
            _: &Connection,
            _: &Value,
        ) -> Result<Value, ApiError> {
            assert!(matches!(op, HostOperation::RemoteInput));
            self.actions += 1;
            Ok(json!({}))
        }
        fn frame(&mut self, _: &Settings, _: Option<&str>) -> Result<Vec<u8>, ApiError> {
            unreachable!()
        }
        fn fetch_balance(&mut self, _: &str) -> Result<HttpBalance, String> {
            unreachable!()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    let mut host = ClockHost {
        store: Store::open(&dir.path().join("autopilot.db")).unwrap(),
        handoff: Some(1).into(),
        actions: 0,
    };
    let key = "remote:takeover";
    host.store
        .put(
            key,
            &json!({"device":"a","name":"fixture","since":6390.,"input":6401.,"seen":6401.}),
        )
        .unwrap();
    host.store
        .put("activity:window", &json!({"what":"手机正在操作"}))
        .unwrap();
    let rt = Runtime {
        moment: DateTime::from_timestamp(10000, 0).unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    let mut input = |who: &str, host: &mut ClockHost| {
        app.post(
            "/api/remote/input",
            &json!({}),
            &json!({"id":who}),
            &rt,
            host,
        )
    };
    assert!(input("a", &mut host).is_err());
    assert_eq!(host.store.get(key).unwrap().unwrap()["device"], "b");
    assert!(input("a", &mut host).is_err());
    assert_eq!(host.actions, 0);
    input("b", &mut host).unwrap();
    assert_eq!(host.actions, 1);
    // Hand the window back and reacquire it on the same device, even at
    // exactly the same wall time. The earlier input belongs to the old lease.
    host.store
        .put(
            key,
            &json!({"device":"b","name":"other","since":6402.,
        "input":6402.,"seen":6402.,"lease_id":"old-lease"}),
        )
        .unwrap();
    host.handoff.set(Some(1));
    assert!(input("b", &mut host).is_err());
    assert_eq!(host.actions, 1);
    input("b", &mut host).unwrap();
    assert_eq!(host.actions, 2);
}

#[test]
fn fs_infra_081_legacy_reader_only_migrates_local_processing_and_permitted_retries() {
    for value in [json!(false), json!("false"), json!(1), json!(null)] {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        let legacy = json!({"print_reader":"joint", "youdao_erase_enabled":value});
        fs::write(&config, legacy.to_string()).unwrap();
        let mut s = Settings::load(dir.path());
        assert_eq!(s.values["print_reader"], "local");
        s.save(json!({"print_reader":"joint"}).as_object().unwrap())
            .unwrap();
        assert_eq!(Settings::load(dir.path()).values["print_reader"], "joint");
        s.save(json!({"youdao_erase_enabled":value}).as_object().unwrap())
            .unwrap();
        assert_eq!(Settings::load(dir.path()).values["print_reader"], "local");
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    assert_eq!(Settings::load(dir.path()).values["print_reader"], "local");
    for input in ["youdao", "assisted", "local", "joint", "unrecognized"] {
        for enabled in [true, false] {
            let raw = json!({"print_reader":input,"youdao_erase_enabled":enabled,"youdao_timeout_seconds":34,"zyb_enabled":false,"keyword_search_enabled":true});
            let encoded = raw.to_string();
            fs::write(&config, &encoded).unwrap();
            let mut s = Settings::load(dir.path());
            let expected = if enabled && matches!(input, "youdao" | "assisted" | "joint") {
                "joint"
            } else {
                "local"
            };
            assert_eq!(s.values["print_reader"], expected);
            assert_eq!(s.values["zyb_enabled"], false);
            assert_eq!(s.values["keyword_search_enabled"], true);
            assert!(!s.values.contains_key("youdao_erase_enabled"));
            assert!(!s.values.contains_key("youdao_timeout_seconds"));
            assert_eq!(fs::read_to_string(&config).unwrap(), encoded);
            s.save(&Default::default()).unwrap();
            let v = Settings::load(dir.path());
            assert_eq!(v.values["print_reader"], expected);
            assert!(!fs::read_to_string(&config).unwrap().contains("youdao"));
            let old = json!({"print_reader":"joint","youdao_erase_enabled":false});
            s.save(old.as_object().unwrap()).unwrap();
            assert_eq!(s.values["print_reader"], "local");
        }
    }
}

#[test]
fn fs_infra_082_retired_balance_and_credential_routes_leave_local_data_untouched() {
    let mut f = PhotoFixture::new("READY");
    let sentinel = f.home.path().join("youdao.key");
    let historical = json!({"total":"historical only"});
    f.db.put("balance:youdao", &historical).unwrap();
    fs::write(&sentinel, b"synthetic retired file").unwrap();
    let device = json!({"id":"local"});
    let read = |app: &mut Workbench, path: &str| -> Value {
        let output = app.get(path, &device, &f.rt, &mut MockHost).unwrap();
        serde_json::from_slice(&output.bytes).unwrap()
    };
    let settings = read(&mut f.app, "/api/settings");
    assert!(settings.get("youdao_credentials").is_none());
    let balances = read(&mut f.app, "/api/balances");
    assert!(balances.get("youdao").is_none());
    assert!(balances.get("u2").is_some() && balances.get("deepseek").is_some());
    for target in ["/api/youdao-key", "/api/balances/youdao-sync"] {
        let res = f.app.post(
            target,
            &json!({"clear":true}),
            &device,
            &f.rt,
            &mut MockHost,
        );
        assert!(matches!(res, Err(ApiError { status: 404, .. })));
    }
    assert_eq!(fs::read(&sentinel).unwrap(), b"synthetic retired file");
    assert_eq!(f.db.get("balance:youdao").unwrap(), Some(historical));
    for (path, allowed) in [
        ("/api/balances/youdao-sync", false),
        ("/api/balances/u2-sync", true),
    ] {
        let req = LocalRequest {
            method: "OPTIONS",
            target: path,
            port: 8770,
            headers: vec![
                ("Host", "127.0.0.1:8770"),
                ("Origin", answer_autopilot::balance::EXTENSION),
            ],
        };
        assert_eq!(
            req.response_headers("application/json")
                .iter()
                .any(|(k, _)| *k == "Access-Control-Allow-Origin"),
            allowed
        );
        assert_eq!(
            http::dispatch(&mut f.app, &req, &mut io::empty(), &f.rt, &mut MockHost).is_ok(),
            allowed
        );
    }
}

#[test]
fn fs_infra_083_uplan_balance_remains_desktop_only_and_bound_to_the_configured_plan() {
    use answer_autopilot::balance::{EXTENSION, U2_SYNC};
    use sha2::{Digest, Sha256};
    let mut fixture = PhotoFixture::new("READY");
    let temp = "tp-example-plan";
    fs::write(fixture.home.path().join("u2.key"), temp).unwrap();
    let body = json!({"account":format!("{:x}",Sha256::digest(temp.as_bytes())),"weekly_remaining":19,"weekly_total":30});
    let local = json!({"id":"local"});
    let dispatch = |app: &mut Workbench, origin: &str, payload: &Value| {
        let raw = serde_json::to_vec(payload).unwrap();
        let len = raw.len().to_string();
        let request = LocalRequest {
            method: "POST",
            target: U2_SYNC,
            port: 8770,
            headers: vec![
                ("Host", "127.0.0.1:8770"),
                ("Origin", origin),
                ("Content-Length", &len),
            ],
        };
        http::dispatch(
            app,
            &request,
            &mut raw.as_slice(),
            &fixture.rt,
            &mut MockHost,
        )
    };
    assert!(
        fixture
            .app
            .post(
                U2_SYNC,
                &body,
                &json!({"id":"mobile"}),
                &fixture.rt,
                &mut MockHost
            )
            .is_err()
    );
    assert!(dispatch(&mut fixture.app, "https://example.invalid", &body).is_err());
    let mut other = body.clone();
    other["account"] = "different".into();
    assert!(dispatch(&mut fixture.app, EXTENSION, &other).is_err());
    assert!(fixture.db.get("balance:u2").unwrap().is_none());
    dispatch(&mut fixture.app, EXTENSION, &body).unwrap();
    let response = fixture
        .app
        .get("/api/balances", &local, &fixture.rt, &mut MockHost)
        .unwrap();
    let v: Value = serde_json::from_slice(&response.bytes).unwrap();
    assert_eq!(v["u2"]["status"], "OK");
    assert_eq!(v["u2"]["items"][0]["total"], "19");
    assert_eq!(v["u2"]["items"][0]["limit"], "30");
    assert!(v.get("youdao").is_none());
}

#[test]
fn fs_infra_080_skip_timestamps_the_ack_risk_without_overwriting_its_journal() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let rt = Runtime {
        moment: "2026-12-01T12:00:00+09:00".parse().unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    for (id, kind) in [(1, "ack"), (2, "answer"), (3, "")] {
        store.connection().execute("INSERT INTO questions(id,group_name,student,status,created_at,updated_at,ack_state)
             VALUES(?,'fixture','甲','READY','2026-12-01T11:00:00+09:00',42,'DUE')",[id]).unwrap();
        let key = format!("delivery_pending:{id}");
        let pending =
            json!({"kind":kind,"phase":"submitting","index":0,"text":"合成内容","at":50.0});
        if !kind.is_empty() {
            store.put(&key, &pending).unwrap();
        }
        app.post(
            "/api/question/action",
            &json!({"id":id,"action":"skip"}),
            &json!({"id":"local"}),
            &rt,
            &mut MockHost,
        )
        .unwrap();
        assert_eq!(
            store.get(&key).unwrap(),
            (!kind.is_empty()).then_some(pending)
        );
        let changed: f64 = store
            .connection()
            .query_row(
                "SELECT updated_at FROM questions WHERE id=? AND status='SKIPPED'",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            changed,
            if kind == "ack" {
                rt.moment.timestamp() as f64
            } else {
                42.
            }
        );
    }
}

#[test]
fn fs_infra_086_an_answer_asked_for_again_is_written_at_full_depth() {
    use answer_autopilot::{answer_flow, brain};

    let dir = tempfile::tempdir().unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let rt = Runtime {
        moment: "2026-12-01T12:00:00+09:00".parse().unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    for id in 1..=4 {
        store.connection().execute(
            "INSERT INTO questions(id,group_name,student,status,kind,created_at,updated_at,answer)
             VALUES(?,'fixture','甲','ANSWERED','阅读理解','2026-12-01T11:00:00+09:00',42,'旧稿')",
            [id],
        ).unwrap();
    }
    let values: serde_json::Map<String, Value> =
        serde_json::from_str(include_str!("../src/settings_defaults.json")).unwrap();
    let depth = |id: i64| {
        let first = answer_flow::first_draft(store.connection(), id).unwrap();
        brain::draft_effort(&values, first, "阅读理解")
    };
    assert_eq!(depth(1), Some("low"));
    for (id, action) in [
        (1, "regenerate"),
        (2, "reclassify"),
        (3, "retry"),
        (4, "set_kind"),
    ] {
        app.post(
            "/api/question/action",
            &json!({"id":id,"action":action,"kind":"阅读理解"}),
            &json!({"id":"local"}),
            &rt,
            &mut MockHost,
        )
        .unwrap();
    }
    // Asking for the answer again, or setting the type by hand, keeps the full depth;
    // retrying a failed step does not.
    assert_eq!(
        (depth(1), depth(2), depth(3), depth(4)),
        (None, None, Some("low"), None)
    );
}

#[test]
fn fs_infra_022_retry_during_submission_keeps_receipt_current() {
    use answer_autopilot::cursor::{journal, ledger};

    let dir = tempfile::tempdir().unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    let mut store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let rt = Runtime {
        moment: "2026-12-01T12:00:00+09:00".parse().unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    store.connection().execute(
        "INSERT INTO questions(id,group_name,student,status,created_at,updated_at,answer,sent_segments)
         VALUES(1,'fixture','甲','SENDING','2026-12-01T11:00:00+09:00',42,'第一段',0)",
        [],
    ).unwrap();
    let snapshot = json!({"id":1,"group_name":"fixture","updated_at":42.0,"sent_segments":0});
    let pending = json!({"kind":"answer","phase":"submitting","index":0,"text":"第一段"});
    store.put("delivery_pending:1", &pending).unwrap();
    store
        .put("delivery_retry:1", &json!({"retry_at":99}))
        .unwrap();
    app.post(
        "/api/question/action",
        &json!({"id":1,"action":"retry"}),
        &json!({"id":"local"}),
        &rt,
        &mut MockHost,
    )
    .unwrap();
    assert_eq!(
        store.get("delivery_retry:1").unwrap().unwrap()["retry_at"],
        0
    );
    assert_eq!(
        store.get("delivery_pending:1").unwrap(),
        Some(pending.clone())
    );
    let db = store.connection_mut();
    let state: String = db
        .query_row("SELECT status FROM questions WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "SENDING");
    let confirmed = journal::confirm_at(
        db,
        &snapshot,
        &pending,
        false,
        "2026-12-01T12:00:01+09:00",
        100.0,
    )
    .unwrap();
    assert_eq!(confirmed, journal::Confirmation::Current);
    let sent: i64 = db
        .query_row("SELECT sent_segments FROM questions WHERE id=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(sent, 1);
    assert_eq!(ledger::recent(db, "fixture", 10).unwrap().len(), 1);
    assert!(store.get("delivery_pending:1").unwrap().is_none());
}

#[test]
fn fs_infra_017_waiting_deadlines_and_manual_retry() {
    use answer_autopilot::overview::late_questions;

    let dir = tempfile::tempdir().unwrap();
    let mut app = Workbench::open(dir.path(), dir.path()).unwrap();
    app.settings.values["duty_hours"] = json!("19:00-08:00");
    app.settings.values["duty_timezone"] = json!("Asia/Tokyo");
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    let rt = Runtime {
        moment: "2026-12-01T12:00:00+09:00".parse().unwrap(),
        pid: 1,
        started_at: "",
        worker_alive: true,
        worker_restarts: 0,
        health: &Value::Null,
    };
    let now = rt.moment.timestamp() as f64;
    for (id, state) in [(1, "COLLECTING"), (2, "READY"), (3, "FAILED")] {
        db.execute(
            "INSERT INTO questions(id,group_name,student,status,created_at)
             VALUES(?,'fixture','甲',?,'2026-12-01T08:00:00+09:00')",
            rusqlite::params![id, state],
        )
        .unwrap();
    }
    let retry = |app: &mut Workbench, id, rt: &Runtime| {
        app.post(
            "/api/question/action",
            &json!({"id":id,"action":"retry"}),
            &json!({"id":"local"}),
            rt,
            &mut MockHost,
        )
        .unwrap();
    };
    retry(&mut app, 3, &rt);
    assert_eq!(store.get("deadline_from:3").unwrap(), Some(json!(now)));
    let later = Runtime {
        moment: rt.moment + chrono::Duration::minutes(2),
        ..rt
    };
    retry(&mut app, 3, &later);
    assert_eq!(store.get("deadline_from:3").unwrap(), Some(json!(now)));

    let late = |time| late_questions(db, &app.settings, time).unwrap();
    assert!(late(now).is_empty());
    for (minutes, expected) in [(16, "ack"), (61, "answer")] {
        let alerts = late(now + f64::from(minutes * 60));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["id"], 3);
        assert_eq!(alerts[0]["kind"], expected);
        assert_eq!(alerts[0]["minutes"], minutes);
    }

    #[cfg(all(windows, feature = "native-ocr"))]
    {
        let mut monitor = Store::open(&dir.path().join("autopilot.db")).unwrap();
        for minutes in [0, 16, 61] {
            answer_autopilot::cursor::kernel::watch_deadlines(
                monitor.connection_mut(),
                &app.settings,
                now + f64::from(minutes * 60),
            )
            .unwrap();
        }
        let mut query = db
            .prepare(
                "SELECT question_id,level FROM events WHERE level IN ('WARN','ERROR') ORDER BY id",
            )
            .unwrap();
        let recorded = query
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(recorded, [(3, "WARN".into()), (3, "ERROR".into())]);
    }
}

#[test]
fn fs_delivery_018_edit_frozen() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../helpdesk/autopilot");
    let mut app = Workbench::open(dir.path(), &bundle).unwrap();
    let store = Store::open(&dir.path().join("autopilot.db")).unwrap();
    let db = store.connection();
    app.settings.values["reply_prefix"] = json!("＠{name} ");
    app.settings.values["max_message_chars"] = json!(500);
    let health = json!({});
    let rt = Runtime {
        moment: DateTime::parse_from_rfc3339("2026-12-01T12:00:00+09:00")
            .unwrap()
            .with_timezone(&Utc),
        pid: 1234,
        started_at: "2026-12-01T11:00:00+09:00",
        worker_alive: true,
        worker_restarts: 0,
        health: &health,
    };
    let mut host = MockHost;
    // The old duplicate address must remain byte-for-byte fixed, for a sent message
    // or a prepared draft. Visual senders have no prefix, including in edited replies.
    for (student, first_body, frozen, done, phase) in [
        (
            "学生甲",
            "＠学生甲 先看骨架。",
            "＠学生甲 ＠学生甲 先看骨架。",
            1,
            None,
        ),
        (
            "学生乙",
            "学生乙，先看骨架。",
            "＠学生乙 学生乙，先看骨架。",
            0,
            Some("prepared"),
        ),
        (
            "学生丙",
            "＠学生丙 先看骨架。",
            "＠学生丙 先看骨架。",
            1,
            None,
        ),
        (
            "wx-visual-0123456789abcdef0123456789abcdef",
            "先看骨架。",
            "先看骨架。",
            1,
            None,
        ),
        (
            "学生丁",
            "【范文开始】\n学生丁，Dear Amy\n【范文结束】",
            "＠学生丁 学生丁，Dear Amy",
            1,
            None,
        ),
    ] {
        db.execute(
            "INSERT INTO questions(group_name,student,status,answer,answer_messages,sent_segments) VALUES('组一',?,'SENDING',?,?,?)",
            rusqlite::params![student, format!("{first_body}\n旧的后段。"), json!([frozen,"旧的后段。"]).to_string(), done],
        ).unwrap();
        let id = db.last_insert_rowid();
        let key = format!("delivery_pending:{id}");
        let pending = phase.map(|phase| {
            let body = json!({"kind":"answer","index":0,"phase":phase,"text":frozen});
            db.execute(
                "INSERT INTO kv(key,value) VALUES(?,?)",
                rusqlite::params![key, body.to_string()],
            )
            .unwrap();
            body
        });
        let mut save = |answer: String| {
            app.post(
                "/api/question/action",
                &json!({"id":id,"action":"save_answer","answer":answer}),
                &json!({"id":"local"}),
                &rt,
                &mut host,
            )
        };
        let row = || {
            db.query_row(
                "SELECT answer_messages,sent_segments,status FROM questions WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap()
        };
        // Changing any fixed text remains forbidden under either formatting policy.
        let before = row();
        assert_eq!(
            save("误改首段。\n新的后段。".into()).err().unwrap().status,
            400
        );
        assert_eq!(row(), before);
        assert_eq!(
            save(format!("{first_body}\n新的后段。")).unwrap().status,
            200
        );
        let after = row();
        assert_eq!(
            serde_json::from_str::<Value>(&after.0).unwrap(),
            json!([frozen, "新的后段。"])
        );
        assert_eq!(after.1, done);
        assert_eq!(after.2, "SENDING");
        if let Some(pending) = pending {
            let actual: String = db
                .query_row("SELECT value FROM kv WHERE key=?", [&key], |r| r.get(0))
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(&actual).unwrap(), pending);
            // A prepared draft mismatching its frozen segment cannot be changed.
            let mut wrong = pending.clone();
            wrong["text"] = json!("不符的待发草稿。");
            db.execute(
                "UPDATE kv SET value=? WHERE key=?",
                rusqlite::params![wrong.to_string(), key],
            )
            .unwrap();
            assert_eq!(
                save(format!("{first_body}\n再次修改后段。"))
                    .err()
                    .unwrap()
                    .status,
                400
            );
            assert_eq!(row(), after);
        }
    }
}
