//! Uses a supplied private HWND or saved screenshots. No window discovery or external API.
#[cfg(all(windows, feature = "native-ocr"))]
fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use answer_autopilot::cursor::{
        chat::frame_crop,
        controls::Rect,
        desktop::DesktopWindow,
        layout,
        navigation::{NativeNavigation, content_shift},
        pixels::Pixels,
        sidebar,
        wecom::Window,
    };
    use answer_vision::{detector::PageOcr, photos};
    use serde_json::{Value, json};
    use std::{
        io::{self, BufRead, Write},
        path::Path,
        sync::{Arc, Mutex},
    };
    let args: Vec<_> = std::env::args_os().collect();
    let ocr = Arc::new(Mutex::new(PageOcr::open(
        Path::new(&args[1]),
        Path::new(&args[2]),
    )?));
    let pixels = |v: &Value| -> Result<Pixels, Box<dyn std::error::Error + Send + Sync>> {
        let im = photos::load(Path::new(v.as_str().ok_or("file")?))?;
        let (w, h) = im.dimensions();
        Ok(Pixels {
            rgb: im.into_raw(),
            width: w as usize,
            height: h as usize,
            scale_x: 1.,
            scale_y: 1.,
        })
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line?)?;
        let result = if let Some(handle) = req["private_handle"].as_i64() {
            #[link(name = "user32")]
            unsafe extern "system" {
                fn GetClassNameW(hwnd: isize, buffer: *mut u16, capacity: i32) -> i32;
            }
            let mut class = [0; 255];
            let n = unsafe { GetClassNameW(handle as isize, class.as_mut_ptr(), 255) };
            if n <= 0
                || String::from_utf16_lossy(&class[..n as usize])
                    != "AnswerRustPrivateMessageReplay"
            {
                return Err("private window class required".into());
            }
            let groups = serde_json::from_value(req["groups"].clone())?;
            let g = req["name"].as_str().ok_or("group")?;
            let mut d = DesktopWindow::new(Window::fixed(handle as isize), ocr.clone(), groups);
            let mut nav =
                NativeNavigation::new(std::path::PathBuf::new(), 72, None);
            nav.select_group(&mut d, g)?;
            let (_, ev) = nav.latest(&mut d, g, true)?;
            json!({"stable":ev.stable,"confirmed":ev.confirmed,"gap":ev.gap,"jump":ev.jump,"rounds":ev.rounds})
        } else if req["older"].is_string() {
            let images = [pixels(&req["file"])?, pixels(&req["older"])?];
            let mut crops = Vec::new();
            for p in images {
                let r = if req["whole"] == true {
                    layout::detect(&p)?.chat
                } else {
                    Rect {
                        left: 0,
                        top: 0,
                        right: p.width as i32,
                        bottom: p.height as i32,
                    }
                };
                crops.push((frame_crop(&p, r)?, r));
            }
            json!(content_shift(
                &crops[0].0,
                crops[0].1,
                &crops[1].0,
                crops[1].1
            ))
        } else {
            let im = pixels(&req["file"])?;
            let l = layout::detect(&im)?;
            let mut engine = ocr.lock().unwrap();
            let groups: Vec<String> = serde_json::from_value(req["groups"].clone())?;
            let mut all = vec![];
            for group in &groups {
                for (u, f) in [(false, false), (true, false), (false, true)] {
                    all.push(sidebar::list_matches(
                        &im,
                        l.sidebar,
                        &mut engine,
                        group,
                        &groups,
                        u,
                        f,
                    )?);
                }
            }
            json!({"search":sidebar::search_point(&im,l.sidebar,&mut engine)?,"badges":sidebar::badge_counts(&im,l.sidebar,&groups,&mut engine)?,
                "choices":all,"empty":sidebar::empty_chat(&im,&mut engine)?.is_some()})
        };
        serde_json::to_writer(&mut out, &result)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}
#[cfg(not(all(windows, feature = "native-ocr")))]
fn main() {
    panic!("requires native-ocr on Windows")
}
