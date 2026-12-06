use std::fs;
use std::path::PathBuf;

const FALLBACK_INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Factory — Proof Packet Inspector</title>
    <link rel="stylesheet" href="/assets/styles.css" />
  </head>
  <body>
    <main class="fallback">
      <h1>Factory — Proof Packet Inspector</h1>
      <p>Web bundle not built yet. Run <code>pnpm --dir apps/web build</code> and rebuild <code>factory-server</code>.</p>
    </main>
    <script type="module" src="/assets/app.js"></script>
  </body>
</html>
"#;

const FALLBACK_STYLES_CSS: &str =
    "body{background:#0a0a0c;color:#f4f4f5;font-family:system-ui,sans-serif;padding:2rem}\n";
const FALLBACK_APP_JS: &str = "export {};\n";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    let assets = [
        (
            "FACTORY_UI_INDEX",
            "../../apps/web/dist/index.html",
            "index.html",
            FALLBACK_INDEX_HTML,
        ),
        (
            "FACTORY_UI_STYLES",
            "../../apps/web/dist/assets/styles.css",
            "styles.css",
            FALLBACK_STYLES_CSS,
        ),
        (
            "FACTORY_UI_APP",
            "../../apps/web/dist/assets/app.js",
            "app.js",
            FALLBACK_APP_JS,
        ),
    ];

    println!("cargo:rerun-if-changed=../../apps/web/dist");
    let dist_ready = assets
        .iter()
        .all(|(_, dist, _, _)| manifest_dir.join(dist).is_file());

    let fallback_dir = out_dir.join("ui-fallback");
    if !dist_ready {
        fs::create_dir_all(&fallback_dir)?;
    }

    for (key, dist, fallback_name, fallback_body) in assets {
        println!("cargo:rerun-if-changed={dist}");
        let path = if dist_ready {
            manifest_dir.join(dist)
        } else {
            let p = fallback_dir.join(fallback_name);
            fs::write(&p, fallback_body)?;
            p
        };
        println!("cargo:rustc-env={key}={}", path.display());
    }

    Ok(())
}
