// headless browser renders a template at 480x640 and hands back one jpeg per frame

use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

use image::ImageFormat;

use crate::config::RenderCfg;
use crate::device::{HEIGHT, WIDTH};

#[derive(Debug)]
pub enum RenderError {
    Chrome(String),
    NoOutput(String),
    Image(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            RenderError::Chrome(s) => write!(f, "browser: {s}"),
            RenderError::NoOutput(s) => write!(f, "no screenshot: {s}"),
            RenderError::Image(s) => write!(f, "image: {s}"),
        }
    }
}

impl Error for RenderError {}

pub fn render(template: &str, cfg: &RenderCfg) -> Result<Vec<u8>, RenderError> {
    render_with(template, cfg, &[])
}

// checks for <!-- roomctl:anim frames=12 ms=1400 --> in an html template
pub fn anim_spec(template: &str) -> Option<(u16, u16)> {
    let text = std::fs::read_to_string(template).ok()?;
    let idx = text.find("roomctl:anim")?;
    let line = text[idx..].lines().next()?;
    let mut frames: u16 = 12;
    let mut ms: u16 = 1500;
    for part in line.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        if let Some(v) = part.strip_prefix("frames=") {
            if let Ok(n) = v.parse::<u16>() {
                frames = n.clamp(2, 36);
            }
        } else if let Some(v) = part.strip_prefix("ms=") {
            if let Ok(n) = v.parse::<u16>() {
                ms = n.clamp(200, 15000);
            }
        }
    }
    Some((frames, ms))
}

pub fn render_animation(
    template: &str,
    cfg: &RenderCfg,
    data: &[(String, String)],
    frames: u16,
    total_ms: u16,
) -> Result<Vec<Vec<u8>>, RenderError> {
    let n = frames.clamp(2, 36) as usize;
    let step_ms = (total_ms as usize / n).max(30);
    let quality = cfg.jpeg_quality.min(54);
    let results: Vec<std::sync::Mutex<Option<Result<Vec<u8>, RenderError>>>> =
        (0..n).map(|_| std::sync::Mutex::new(None)).collect();

    // render in up to 6 parallel browser workers with isolated profiles
    let workers = 6.min(n);
    std::thread::scope(|s| {
        for w in 0..workers {
            let results = &results;
            s.spawn(move || {
                for i in (w..n).step_by(workers) {
                    let mut fdata = data.to_vec();
                    fdata.push(("anim_i".to_string(), i.to_string()));
                    fdata.push(("anim_n".to_string(), n.to_string()));
                    fdata.push(("anim_t".to_string(), format!("{:.4}", i as f64 / n as f64)));
                    let budget = 80 + i * step_ms;
                    let r = render_frame_opts(template, cfg, &fdata, quality, Some(w), Some(budget));
                    *results[i].lock().unwrap() = Some(r);
                }
            });
        }
    });

    let mut out = Vec::with_capacity(n);
    for slot in results {
        let r = slot.into_inner().unwrap().ok_or_else(|| RenderError::NoOutput("missing frame".into()))?;
        out.push(r?);
    }
    Ok(out)
}

// {{key}} tokens in the template are replaced before the shot, so a page can show live data
pub fn render_with(
    template: &str,
    cfg: &RenderCfg,
    data: &[(String, String)],
) -> Result<Vec<u8>, RenderError> {
    render_frame_opts(template, cfg, data, cfg.jpeg_quality, None, None)
}

fn render_frame_opts(
    template: &str,
    cfg: &RenderCfg,
    data: &[(String, String)],
    quality: u8,
    worker: Option<usize>,
    virtual_ms: Option<usize>,
) -> Result<Vec<u8>, RenderError> {
    let suffix = worker.map(|w| format!("_{w}")).unwrap_or_default();
    let page_path = match std::fs::read(template) {
        Err(_) => PathBuf::from(template),
        Ok(bytes) => {
            let mut text = String::from_utf8_lossy(&bytes).to_string();
            for (key, value) in data {
                text = text.replace(&format!("{{{{{}}}}}", key), value);
            }
            // write next to the template so relative assets in it still resolve
            let parent = Path::new(template).parent().unwrap_or(Path::new("."));
            let filled = parent.join(format!(".roomctl_frame{suffix}.html"));
            if std::fs::write(&filled, text).is_err() {
                return Err(RenderError::Image("cannot write the filled template".to_string()));
            }
            filled
        }
    };

    let abs_page = std::fs::canonicalize(&page_path).unwrap_or(page_path);
    let abs_str = abs_page.display().to_string();
    let clean_page = strip_win_prefix(&abs_str);
    let url = format!("file:///{}", clean_page.replace('\\', "/"));

    let out = std::env::temp_dir().join(format!("roomctl_frame{suffix}.png"));
    // remove any previous frame so a failed render can never silently recycle stale pixels
    let _ = std::fs::remove_file(&out);

    let profile = std::env::temp_dir().join(format!("roomctl_browser_profile{suffix}"));
    let size = format!("--window-size={WIDTH},{HEIGHT}");
    let shot = format!("--screenshot={}", out.display());
    let user_dir = format!("--user-data-dir={}", profile.display());

    let browser = resolve_browser(&cfg.chrome);
    let mut cmd = std::process::Command::new(&browser);
    cmd.args([
        "--headless=new",
        "--no-sandbox",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        "--hide-scrollbars",
        &user_dir,
        &size,
        &shot,
    ]);
    if let Some(ms) = virtual_ms {
        cmd.arg(format!("--virtual-time-budget={ms}"));
    }
    cmd.arg(&url);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    let run = cmd
        .output()
        .map_err(|e| RenderError::Chrome(format!("{browser}: {e}")))?;

    let png = match std::fs::read(&out) {
        Ok(p) if !p.is_empty() => p,
        _ => {
            let err = String::from_utf8_lossy(&run.stderr).trim().to_string();
            return Err(RenderError::NoOutput(if err.is_empty() {
                format!("browser exited with {}", run.status)
            } else {
                err
            }));
        }
    };

    let img = image::load_from_memory_with_format(&png, ImageFormat::Png)
        .map_err(|e| RenderError::Image(e.to_string()))?;
    encode_jpeg_420(&img, quality).map_err(RenderError::Image)
}

// Mystique hardware JPEG decoder requires 480x640 baseline 4:2:0 (SOF0 Y=0x22, Cb/Cr=0x11)
pub fn encode_jpeg_420(img: &image::DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let rgb = if img.width() != WIDTH || img.height() != HEIGHT {
        img.resize_exact(WIDTH, HEIGHT, image::imageops::FilterType::Lanczos3)
            .to_rgb8()
    } else {
        img.to_rgb8()
    };
    Ok(crate::jpeg420::encode_rgb(rgb.as_raw(), WIDTH, HEIGHT, quality))
}

fn strip_win_prefix(s: &str) -> &str {
    s.strip_prefix(r"\\?\").unwrap_or(s)
}

fn resolve_browser(configured: &str) -> String {
    if Path::new(configured).exists() {
        return configured.to_string();
    }
    let candidates = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return c.to_string();
        }
    }
    configured.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_antigravity_template_fresh() {
        let cfg = RenderCfg::default();
        let data = vec![
            ("cpu_temp".to_string(), "68".to_string()),
            ("cpu_load".to_string(), "42".to_string()),
            ("gpu_temp".to_string(), "51".to_string()),
            ("gpu_load".to_string(), "30".to_string()),
            ("ram_gb".to_string(), "18.4".to_string()),
            ("ram_total_gb".to_string(), "64".to_string()),
            ("ram_pct".to_string(), "29".to_string()),
            ("ag_model".to_string(), "Gemini 4 Neon".to_string()),
            ("ag_dir".to_string(), "room".to_string()),
            ("ag_last".to_string(), "Live LCD telemetry streaming works!".to_string()),
            ("ag_age".to_string(), "live now".to_string()),
            ("ag_turns".to_string(), "12".to_string()),
            ("ag_tokens".to_string(), "45.2k".to_string()),
        ];
        let jpeg = render_with("templates/antigravity.html", &cfg, &data).expect("render failed");
        assert!(jpeg.len() > 2000 && jpeg[0] == 0xFF && jpeg[1] == 0xD8, "must be a real jpeg");
        // verify SOF0 (FF C0) is 4:2:0 baseline (Y=0x22, Cb=0x11, Cr=0x11)
        let pos = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).expect("missing SOF0");
        assert_eq!(jpeg[pos + 9], 3);
        assert_eq!(jpeg[pos + 11], 0x22, "Y must be 4:2:0 (0x22)");
        assert_eq!(jpeg[pos + 14], 0x11, "Cb must be 0x11");
        assert_eq!(jpeg[pos + 17], 0x11, "Cr must be 0x11");
        // verify standard decoder decodes it cleanly at 480x640
        let decoded = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg).expect("invalid jpeg");
        assert_eq!((decoded.width(), decoded.height()), (WIDTH, HEIGHT));
        let _ = std::fs::write(
            r"C:\Users\TS\.gemini\antigravity\brain\b5f171b0-8d0b-4c82-b5f2-8831f1566c9d\scratch\jpeg420_out.jpg",
            &jpeg,
        );
        println!("4:2:0 baseline JPEG OK: {} bytes, {}x{}", jpeg.len(), decoded.width(), decoded.height());
    }

    #[test]
    fn renders_animated_template_frames() {
        let spec = anim_spec("templates/anim-cyber-ring.html").expect("missing anim spec");
        assert!(spec.0 >= 8 && spec.1 >= 500);
        let cfg = RenderCfg::default();
        let data = vec![
            ("cpu_temp".to_string(), "65".to_string()),
            ("cpu_load".to_string(), "38".to_string()),
            ("gpu_temp".to_string(), "50".to_string()),
            ("ram_pct".to_string(), "42".to_string()),
        ];
        let frames = render_animation("templates/anim-cyber-ring.html", &cfg, &data, 4, 800)
            .expect("anim render failed");
        assert_eq!(frames.len(), 4);
        assert_ne!(frames[0], frames[2], "animated frames must actually change");
        println!("animated template OK: {} frames ({} bytes frame 0)", frames.len(), frames[0].len());
    }
}
