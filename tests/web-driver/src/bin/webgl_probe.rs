//! Which browsers on this machine give a page WebGL2 or WebGPU in headless mode, and with which
//! settings. Run it when the web build cannot draw: `taco-webgl-probe firefox`.

use std::process::ExitCode;

use serde_json::json;
use taco_web_driver::{Browser, Kind, Launch};

const PROBE: &str = r#"(() => {
  const c = document.createElement("canvas");
  const gl2 = c.getContext("webgl2");
  const c1 = document.createElement("canvas");
  const gl1 = c1.getContext("webgl");
  return `size=${innerWidth}x${innerHeight}@${devicePixelRatio} webgl2=${!!gl2} webgl=${!!gl1} navigator.gpu=${"gpu" in navigator} renderer=${gl2 ? gl2.getParameter(gl2.RENDERER) : "-"}`;
})()"#;

fn variant(kind: Kind, args: &[&str], prefs: &[(&str, bool)], env: &[(&str, &str)]) -> Launch {
    let mut launch = Launch::plain(kind);
    launch.args = args.iter().map(|a| (*a).to_owned()).collect();
    launch.prefs = prefs.iter().map(|(k, v)| ((*k).to_owned(), json!(*v))).collect();
    launch.env = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    launch
}

fn main() -> ExitCode {
    let name = std::env::args().nth(1).unwrap_or_else(|| "firefox".into());
    let kind = match Kind::parse(&name) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let variants: Vec<(&str, Launch)> = match kind {
        Kind::Firefox => vec![
            ("default", variant(kind, &[], &[], &[])),
            ("force-enabled", variant(kind, &[], &[("webgl.force-enabled", true)], &[])),
            (
                "software webrender",
                variant(
                    kind,
                    &[],
                    &[
                        ("webgl.force-enabled", true),
                        ("gfx.webrender.software", true),
                        ("gfx.webrender.software.opengl", true),
                        ("webgl.disable-angle", false),
                    ],
                    &[],
                ),
            ),
            (
                "env MOZ_WEBRENDER=0 with force",
                variant(
                    kind,
                    &[],
                    &[("webgl.force-enabled", true)],
                    &[("MOZ_WEBRENDER", "0"), ("LIBGL_ALWAYS_SOFTWARE", "1")],
                ),
            ),
            (
                "software GL (llvmpipe)",
                variant(
                    kind,
                    &[],
                    &[("webgl.force-enabled", true), ("webgl.out-of-process", false)],
                    &[("LIBGL_ALWAYS_SOFTWARE", "1")],
                ),
            ),
        ],
        Kind::Chromium => vec![
            ("default", variant(kind, &[], &[], &[])),
            (
                "swiftshader",
                variant(
                    kind,
                    &["--enable-unsafe-swiftshader", "--use-angle=swiftshader", "--ignore-gpu-blocklist"],
                    &[],
                    &[],
                ),
            ),
            (
                "gl",
                variant(
                    kind,
                    &["--use-gl=angle", "--use-angle=gl", "--ignore-gpu-blocklist", "--enable-unsafe-swiftshader"],
                    &[],
                    &[],
                ),
            ),
        ],
    };
    for (label, launch) in variants {
        let line = match Browser::launch(&launch).and_then(|mut b| {
            b.goto("about:blank")?;
            let line = b.eval(PROBE);
            b.close();
            line
        }) {
            Ok(v) => v.as_str().unwrap_or("").to_owned(),
            Err(e) => format!("error: {}", e.lines().next().unwrap_or("")),
        };
        println!("{name} / {label}: {line}");
    }
    ExitCode::SUCCESS
}
