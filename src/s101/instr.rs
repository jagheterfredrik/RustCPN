//! Parses S-100 drawing instruction strings ("ViewingGroup:27010;
//! DrawingPriority:24;PointInstruction:BOYCON11;…") into the few primitives
//! the renderer draws.

#[derive(Clone, Debug, PartialEq)]
pub enum LineRef {
    Named(String),
    /// An inline `_simple_` style: dash (start, length) pairs, repeat
    /// interval, width and colour token.
    Simple {
        dashes: Vec<(f32, f32)>,
        interval: f32,
        width: f32,
        color: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Prim {
    /// `geo`: the rotation is from true north (GeographicCRS), not the screen.
    Point {
        symbol: String,
        rotation: f32,
        geo: bool,
        scale: f32,
        offset: [f32; 2],
    },
    Line(LineRef),
    Fill {
        token: String,
        transparency: f32,
    },
    Pattern(String),
    Text {
        text: String,
        offset: [f32; 2],
        color: String,
        size: f32,
        align: [f32; 2],
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub prim: Prim,
    pub priority: i32,
    pub over_radar: bool,
    pub viewing_group: u32,
    /// The viewing group is one of the hover-only information markers.
    pub info_marker: bool,
    /// Hidden at scales smaller than 1:scale_min.
    pub scale_min: Option<f64>,
}

/// Undo the DEF string encoding of text (`&c` → `:`, `&s` → `;`, …).
pub fn decode_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '&' {
            match it.next() {
                Some('c') => out.push(':'),
                Some('s') => out.push(';'),
                Some('m') => out.push(','),
                Some('a') => out.push('&'),
                Some(o) => {
                    out.push('&');
                    out.push(o);
                }
                None => out.push('&'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn nums(p: &str) -> Vec<f32> {
    p.split(',').map(|x| x.trim().parse().unwrap_or(0.0)).collect()
}

/// The primitives in one feature's instruction string, in order. Augmented
/// geometry (rays and arcs built from the feature) is skipped.
pub fn parse(s: &str) -> Vec<Item> {
    let mut out = Vec::new();
    let mut priority = 0;
    let mut over_radar = false;
    let mut vg = 0;
    let mut info = false;
    let mut scale_min = None;
    let mut offset = [0.0f32; 2];
    let mut rotation = 0.0f32;
    let mut geo = false;
    let mut scale = 1.0f32;
    let mut font_color = "CHBLK".to_string();
    let mut font_size = 10.0f32;
    let mut align = [0.0f32, 0.0];
    let mut augmented = false;
    let mut dashes: Vec<(f32, f32)> = Vec::new();
    let mut simple: Option<LineRef> = None;

    for ins in s.split(';') {
        let (key, p) = ins.split_once(':').unwrap_or((ins, ""));
        let item = |prim: Prim| Item { prim, priority, over_radar, viewing_group: vg, info_marker: info, scale_min };
        match key {
            "ViewingGroup" => {
                let groups: Vec<u32> = p.split(',').filter_map(|v| v.trim().parse().ok()).collect();
                vg = groups.first().copied().unwrap_or(0);
                info = groups.iter().any(|g| (90020..=90022).contains(g));
            }
            "DrawingPriority" => priority = p.trim().parse().unwrap_or(0),
            "DisplayPlane" => over_radar = p.trim().eq_ignore_ascii_case("OverRadar"),
            "ScaleMinimum" => scale_min = p.trim().parse().ok(),
            "LocalOffset" => {
                let v = nums(p);
                offset = [v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0)];
            }
            "Rotation" => {
                rotation = p.rsplit(',').next().and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
                geo = p.contains("GeographicCRS");
            }
            "ScaleFactor" => scale = p.trim().parse().unwrap_or(1.0),
            "FontColor" => font_color = p.split(',').next().unwrap_or("CHBLK").trim().to_string(),
            "FontSize" => font_size = p.trim().parse().unwrap_or(10.0),
            "TextAlignHorizontal" => {
                align[0] = match p.trim() {
                    "Center" => 0.5,
                    "End" => 1.0,
                    _ => 0.0,
                }
            }
            "TextAlignVertical" => {
                align[1] = match p.trim() {
                    "Center" => 0.5,
                    "Bottom" => 1.0,
                    _ => 0.0,
                }
            }
            "AugmentedPoint" | "AugmentedRay" | "AugmentedPath" | "ArcByRadius" | "Annulus" => augmented = true,
            "ClearGeometry" => augmented = false,
            "Dash" => {
                let v = nums(p);
                dashes.push((v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0)));
            }
            "LineStyle" => {
                let v: Vec<&str> = p.split(',').collect();
                if v.first().map(|s| s.trim()) == Some("_simple_") {
                    simple = Some(LineRef::Simple {
                        dashes: std::mem::take(&mut dashes),
                        interval: v.get(1).and_then(|x| x.trim().parse().ok()).unwrap_or(0.0),
                        width: v.get(2).and_then(|x| x.trim().parse().ok()).unwrap_or(0.32),
                        color: v.get(3).map(|x| x.trim().to_string()).unwrap_or_else(|| "CHBLK".into()),
                    });
                }
            }
            _ if augmented && key.ends_with("Instruction") => {}
            "PointInstruction" => {
                out.push(item(Prim::Point { symbol: p.trim().to_string(), rotation, geo, scale, offset }));
            }
            "LineInstruction" | "LineInstructionUnsuppressed" => {
                let name = p.split(',').next().unwrap_or("").trim();
                let r = if name == "_simple_" { simple.clone() } else { Some(LineRef::Named(name.to_string())) };
                if let Some(r) = r {
                    out.push(item(Prim::Line(r)));
                }
            }
            "ColorFill" => {
                let v: Vec<&str> = p.split(',').collect();
                let token = v.first().map(|t| t.trim()).unwrap_or("");
                if !token.is_empty() {
                    let transparency = v.get(1).and_then(|t| t.trim().parse().ok()).unwrap_or(0.0);
                    out.push(item(Prim::Fill { token: token.to_string(), transparency }));
                }
            }
            "AreaFillReference" => out.push(item(Prim::Pattern(p.trim().to_string()))),
            "TextInstruction" => {
                let text = decode_text(p);
                if !text.trim().is_empty() {
                    out.push(item(Prim::Text { text, offset, color: font_color.clone(), size: font_size, align }));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buoy() {
        let items = parse(
            "AlertReference:NavHazard;Hover:true;ViewingGroup:27010;DrawingPriority:24;DisplayPlane:UnderRadar;\
             PointInstruction:BOYCON11;LocalOffset:-3.51,3.51;TextAlignHorizontal:End;FontSize:10;FontColor:CHBLK;\
             ViewingGroup:21,27010;DrawingPriority:24;TextInstruction:by Sandhamn&m 5",
        );
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0].prim, Prim::Point { symbol, .. } if symbol == "BOYCON11"));
        let Prim::Text { text, offset, align, .. } = &items[1].prim else { panic!() };
        assert_eq!(text, "by Sandhamn, 5");
        assert_eq!(*offset, [-3.51, 3.51]);
        assert_eq!(align[0], 1.0);
        assert_eq!(items[1].viewing_group, 21);
    }

    #[test]
    fn simple_line_and_fill() {
        let items = parse("ColorFill:DEPVS;Dash:0,3.6;LineStyle:_simple_,5.4,0.32,CHGRD;LineInstruction:_simple_");
        assert!(matches!(&items[0].prim, Prim::Fill { token, .. } if token == "DEPVS"));
        let Prim::Line(LineRef::Simple { dashes, interval, color, .. }) = &items[1].prim else { panic!() };
        assert_eq!(dashes, &[(0.0, 3.6)]);
        assert_eq!(*interval, 5.4);
        assert_eq!(color, "CHGRD");
    }

    #[test]
    fn augmented_skipped() {
        let items = parse("AugmentedRay:GeographicCRS,90,PortrayalCRS,25;LineInstruction:LIGHTS;ClearGeometry;PointInstruction:LIGHTS11");
        assert_eq!(items.len(), 1);
    }
}
