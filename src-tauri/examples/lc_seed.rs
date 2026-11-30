//! Test-only: fills a LightCraft library through lightcraft-cli.
//!   lc_seed <cli> <library> <photo folder> [<edited .lrcat to copy settings, flags from>]
//! Without a catalog, photos get a random-ish cull (flags, stars, labels) and no edits.
use retoucan_lib::{catalog, lightcraft};
use serde_json::{json, Value};
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let mut c = lightcraft::Conn::headless(Path::new(&a[1]), Some(Path::new(&a[2])))?;
    let r = c.exec("library.import", json!({"paths": [a[3]], "mode": "add"}))?;
    println!("import: {} photos", r["imported"].as_array().map(|v| v.len()).unwrap_or(0));
    let photos = lightcraft::list(&mut c)?;
    let cat = a.get(4).map(|p| catalog::photos(Path::new(p))).transpose()?;
    for (i, p) in photos.iter().enumerate() {
        let path = p.path.clone().unwrap();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        c.exec("library.select", json!({"ids": [p.id], "active": p.id}))?;
        let (flag, rating, label) = match &cat {
            Some(cat) => {
                let cp = cat.iter().find(|x| x.path.file_name().unwrap().to_string_lossy() == name).unwrap();
                let s = serde_json::from_value::<serde_json::Map<String, Value>>(cp.settings.clone())?;
                c.exec("develop.merge", json!({"settings": lightcraft::to_lightcraft(&s), "label": "My edit"}))?;
                (["reject", "none", "pick"][(cp.pick as i64 + 1) as usize], cp.rating.unwrap_or(0.0) as u8, cp.label.clone())
            }
            None => (
                ["pick", "pick", "none", "pick", "reject", "none", "pick"][i % 7],
                [0u8, 3, 4, 0, 5, 2, 3][i % 7],
                [None, Some("Green".to_string()), None, Some("Red".into()), None, None, Some("Blue".into())][i % 7].clone(),
            ),
        };
        c.exec("photo.flag", json!({"flag": flag, "ids": [p.id]}))?;
        c.exec("photo.rate", json!({"rating": rating, "ids": [p.id]}))?;
        if let Some(l) = label {
            c.exec("photo.label", json!({"label": l.to_lowercase(), "ids": [p.id]}))?;
        }
    }
    let _ = c.exec("library.compact", json!({}));
    println!("seeded {} photos", photos.len());
    Ok(())
}
