use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let assets = [
        (
            "FACTORY_UI_INDEX",
            "../../apps/web/dist/index.html",
            "../../ui/index.html",
        ),
        (
            "FACTORY_UI_STYLES",
            "../../apps/web/dist/assets/styles.css",
            "../../ui/styles.css",
        ),
        (
            "FACTORY_UI_APP",
            "../../apps/web/dist/assets/app.js",
            "../../ui/app.js",
        ),
    ];

    println!("cargo:rerun-if-changed=../../apps/web/dist");
    let dist_ready = assets
        .iter()
        .all(|(_, dist, _)| manifest_dir.join(dist).is_file());
    for (key, dist, legacy) in assets {
        println!("cargo:rerun-if-changed={dist}");
        println!("cargo:rerun-if-changed={legacy}");
        let path = manifest_dir.join(if dist_ready { dist } else { legacy });
        println!("cargo:rustc-env={key}={}", path.display());
    }

    Ok(())
}
