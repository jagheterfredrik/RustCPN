//! The S-101 Portrayal Catalogue: colour palettes, symbols, line styles, area
//! fills and context parameters (the Lua rules are loaded by `host`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use roxmltree::{Document, Node};

#[derive(Clone, Debug)]
pub struct Pen {
    pub width: f32,
    pub color: String,
}

#[derive(Clone, Debug, Default)]
pub struct LineStyle {
    /// Length of one repeat in mm (0: continuous).
    pub interval: f32,
    pub pen: Option<Pen>,
    /// (start, length) in mm within the interval.
    pub dashes: Vec<(f32, f32)>,
    /// (symbol, position along the interval in mm).
    pub symbols: Vec<(String, f32)>,
    /// Sideways offset in mm (composite styles).
    pub offset: f32,
}

#[derive(Clone, Debug)]
pub struct AreaFill {
    pub symbol: String,
    /// Repeat vectors in mm.
    pub v1: [f32; 2],
    pub v2: [f32; 2],
}

#[derive(Clone, Debug)]
pub struct ContextParam {
    pub id: String,
    pub kind: String,
    pub default: String,
}

pub struct Catalogue {
    pub root: PathBuf,
    /// Palette name ("Day", "Dusk", "Night") → token → sRGB.
    pub palettes: HashMap<String, HashMap<String, [u8; 3]>>,
    /// Palette name → its SVG stylesheet.
    pub css: HashMap<String, String>,
    /// Colour tokens in catalogue order.
    pub tokens: Vec<String>,
    pub symbols: HashMap<String, PathBuf>,
    /// Line style name → its parts (one unless composite).
    pub line_styles: HashMap<String, Vec<LineStyle>>,
    pub area_fills: HashMap<String, AreaFill>,
    pub params: Vec<ContextParam>,
}

fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| c.tag_name().name() == name)
}

fn num(n: Node, name: &str) -> Option<f32> {
    child(n, name)?.text()?.trim().parse().ok()
}

fn parse_line_style(n: Node) -> LineStyle {
    let pen = child(n, "pen").map(|p| Pen {
        width: p.attribute("width").and_then(|w| w.parse().ok()).unwrap_or(0.32),
        color: child(p, "color").and_then(|c| c.text()).unwrap_or("CHBLK").trim().to_string(),
    });
    let dashes = n
        .children()
        .filter(|c| c.tag_name().name() == "dash")
        .filter_map(|d| Some((num(d, "start")?, num(d, "length")?)))
        .collect();
    let symbols = n
        .children()
        .filter(|c| c.tag_name().name() == "symbol")
        .filter_map(|s| Some((s.attribute("reference")?.to_string(), num(s, "position").unwrap_or(0.0))))
        .collect();
    LineStyle {
        interval: num(n, "intervalLength").unwrap_or(0.0),
        pen,
        dashes,
        symbols,
        offset: n.attribute("offset").and_then(|o| o.parse().ok()).unwrap_or(0.0),
    }
}

fn read_dir_xml(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "xml") {
                if let (Some(stem), Ok(s)) = (p.file_stem(), std::fs::read_to_string(&p)) {
                    out.push((stem.to_string_lossy().into_owned(), s));
                }
            }
        }
    }
    out
}

impl Catalogue {
    /// `root` is the `PortrayalCatalog` folder.
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let pc = std::fs::read_to_string(root.join("portrayal_catalogue.xml"))?;
        let doc = Document::parse(&pc)?;
        let mut symbols = HashMap::new();
        let mut params = Vec::new();
        for n in doc.descendants() {
            match n.tag_name().name() {
                "symbol" => {
                    if let (Some(id), Some(f)) = (n.attribute("id"), child(n, "fileName").and_then(|c| c.text())) {
                        symbols.insert(id.to_string(), root.join("Symbols").join(f.trim()));
                    }
                }
                "parameter" if n.ancestors().any(|a| a.tag_name().name() == "context") => {
                    if let Some(id) = n.attribute("id") {
                        params.push(ContextParam {
                            id: id.to_string(),
                            kind: child(n, "type").and_then(|c| c.text()).unwrap_or("String").trim().to_string(),
                            default: child(n, "default").and_then(|c| c.text()).unwrap_or("").trim().to_string(),
                        });
                    }
                }
                _ => {}
            }
        }

        let cp = std::fs::read_to_string(root.join("ColorProfiles/colorProfile.xml"))?;
        let doc = Document::parse(&cp)?;
        let mut palettes = HashMap::new();
        let mut css = HashMap::new();
        let mut tokens = Vec::new();
        for c in doc.descendants().filter(|n| n.tag_name().name() == "color") {
            if let Some(t) = c.attribute("token") {
                tokens.push(t.to_string());
            }
        }
        for p in doc.descendants().filter(|n| n.tag_name().name() == "palette") {
            let name = p.attribute("name").unwrap_or("Day").to_string();
            if let Some(f) = p.attribute("css") {
                if let Ok(s) = std::fs::read_to_string(root.join("Symbols").join(f)) {
                    css.insert(name.clone(), s);
                }
            }
            let mut m = HashMap::new();
            for item in p.children().filter(|n| n.tag_name().name() == "item") {
                let (Some(t), Some(rgb)) = (item.attribute("token"), child(item, "srgb")) else { continue };
                let ch = |k| num(rgb, k).unwrap_or(0.0).clamp(0.0, 255.0) as u8;
                m.insert(t.to_string(), [ch("red"), ch("green"), ch("blue")]);
            }
            palettes.insert(name, m);
        }
        anyhow::ensure!(palettes.contains_key("Day"), "colour profile has no Day palette");

        let mut line_styles = HashMap::new();
        for (name, s) in read_dir_xml(&root.join("LineStyles")) {
            let Ok(doc) = Document::parse(&s) else { continue };
            let r = doc.root_element();
            let parts = match r.tag_name().name() {
                "lineStyle" => vec![parse_line_style(r)],
                "compositeLineStyle" => r
                    .children()
                    .filter(|c| c.tag_name().name() == "lineStyle")
                    .map(parse_line_style)
                    .collect(),
                _ => continue,
            };
            line_styles.insert(name, parts);
        }

        let mut area_fills = HashMap::new();
        for (name, s) in read_dir_xml(&root.join("AreaFills")) {
            let Ok(doc) = Document::parse(&s) else { continue };
            let r = doc.root_element();
            let (Some(sym), Some(v1), Some(v2)) =
                (child(r, "symbol").and_then(|c| c.attribute("reference")), child(r, "v1"), child(r, "v2"))
            else {
                continue;
            };
            let v = |n| [num(n, "x").unwrap_or(0.0), num(n, "y").unwrap_or(0.0)];
            area_fills.insert(name, AreaFill { symbol: sym.to_string(), v1: v(v1), v2: v(v2) });
        }

        Ok(Catalogue { root: root.to_path_buf(), palettes, css, tokens, symbols, line_styles, area_fills, params })
    }
}
