use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

type Schemes = BTreeMap<String, BTreeMap<String, String>>;

fn main() -> Result<(), Box<dyn Error>> {
    let path = "../thalvi-app/ui/palette.json";
    println!("cargo:rerun-if-changed={path}");
    let palettes: BTreeMap<String, Schemes> = serde_json::from_slice(&fs::read(path)?)?;
    let mut source = String::new();
    for (look, schemes) in palettes {
        for (scheme, colours) in schemes {
            let name = format!("{look}_{scheme}_palette").to_ascii_uppercase();
            writeln!(source, "const {name}: Palette = Palette {{")?;
            for (role, colour) in colours {
                let rgba = channels(&colour)?;
                writeln!(source, "    {role}: Color({rgba:?}),")?;
            }
            writeln!(source, "}};")?;
        }
    }
    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    fs::write(out.join("palette.rs"), source)?;
    Ok(())
}

fn channels(colour: &str) -> Result<[u8; 4], Box<dyn Error>> {
    let hex = colour
        .strip_prefix('#')
        .filter(|value| {
            matches!(value.len(), 6 | 8) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .ok_or_else(|| format!("{colour} is not a #rrggbb or #rrggbbaa colour"))?;
    let mut rgba = [255; 4];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (channel, pair) in rgba.iter_mut().zip(pairs) {
        *channel = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    Ok(rgba)
}
