//! Renders one seamless loop of the logo orb (phase 0..1, one spin plus one lump cycle) as
//! raw straight-alpha sRGB RGBA8 frames, concatenated, for the website's animated logo.
//!
//! cargo run -p stinkshot-logo --release --example web_loop -- <size> <frames> <out.rgba>

use std::io::Write;
use stinkshot_logo::Opts;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let size: u32 = a.get(1).and_then(|s| s.parse().ok()).unwrap_or(192);
    let frames: u32 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(96);
    let out = a.get(3).cloned().unwrap_or_else(|| "orb.rgba".into());
    let mut f = std::io::BufWriter::new(std::fs::File::create(&out).expect("create output"));
    for i in 0..frames {
        // The large icon's framing and shading (no particle room), with the About page's
        // fine surface displacement, at phase i / frames.
        let mut o = Opts::icon(size.max(128));
        o.size = size;
        o.t = i as f32 / frames as f32;
        o.disp = 0.02;
        o.ss = 4;
        f.write_all(&stinkshot_logo::render(&o))
            .expect("write frame");
        eprint!("\r{}/{frames}", i + 1);
    }
    eprintln!();
}
