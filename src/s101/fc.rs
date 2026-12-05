//! The parts of the S-101 Feature Catalogue the portrayal rules need: feature
//! types with their attribute bindings, simple and complex attributes, and the
//! S-57 aliases that link S-101 codes to the acronyms in the tiles.

use std::collections::HashMap;

use roxmltree::{Document, Node};

#[derive(Clone, Debug)]
pub struct Binding {
    pub attr: String,
    pub lower: u32,
    /// None: unbounded.
    pub upper: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct FeatureType {
    pub aliases: Vec<String>,
    pub bindings: Vec<Binding>,
    /// "point", "curve", "surface", …
    pub primitives: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct SimpleAttr {
    pub code: String,
    pub aliases: Vec<String>,
    pub value_type: String,
}

#[derive(Clone, Debug)]
pub struct ComplexAttr {
    pub code: String,
    pub aliases: Vec<String>,
    pub bindings: Vec<Binding>,
}

#[derive(Default)]
pub struct Fc {
    pub features: HashMap<String, FeatureType>,
    pub simple: HashMap<String, SimpleAttr>,
    pub complex: HashMap<String, ComplexAttr>,
    pub information: Vec<String>,
    pub info_assocs: Vec<String>,
    pub feature_assocs: Vec<String>,
    pub roles: Vec<String>,
}

fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| c.tag_name().name() == name)
}

fn text(n: Node, name: &str) -> String {
    child(n, name).and_then(|c| c.text()).unwrap_or("").trim().to_string()
}

fn aliases(n: Node) -> Vec<String> {
    n.children()
        .filter(|c| c.tag_name().name() == "alias")
        .filter_map(|c| c.text())
        .map(|s| s.trim().to_string())
        .collect()
}

fn bindings(n: Node, tag: &str) -> Vec<Binding> {
    n.children()
        .filter(|c| c.tag_name().name() == tag)
        .filter_map(|b| {
            let attr = child(b, "attribute")?.attribute("ref")?.to_string();
            let m = child(b, "multiplicity");
            let lower = m.map(|m| text(m, "lower")).and_then(|s| s.parse().ok()).unwrap_or(0);
            let upper = m.and_then(|m| child(m, "upper")).and_then(|u| {
                if u.attribute("infinite") == Some("true") { None } else { u.text()?.trim().parse().ok() }
            });
            Some(Binding { attr, lower, upper })
        })
        .collect()
}

impl Fc {
    pub fn parse(xml: &str) -> anyhow::Result<Self> {
        let doc = Document::parse(xml)?;
        let mut fc = Fc::default();
        for n in doc.descendants() {
            match n.tag_name().name() {
                "S100_FC_SimpleAttribute" => {
                    let code = text(n, "code");
                    fc.simple.insert(
                        code.clone(),
                        SimpleAttr { code, aliases: aliases(n), value_type: text(n, "valueType") },
                    );
                }
                "S100_FC_ComplexAttribute" => {
                    let code = text(n, "code");
                    fc.complex.insert(
                        code.clone(),
                        ComplexAttr { code, aliases: aliases(n), bindings: bindings(n, "subAttributeBinding") },
                    );
                }
                "S100_FC_FeatureType" => {
                    let code = text(n, "code");
                    let primitives = n
                        .children()
                        .filter(|c| c.tag_name().name() == "permittedPrimitives")
                        .filter_map(|c| c.text())
                        .map(|s| s.trim().to_string())
                        .collect();
                    fc.features.insert(
                        code.clone(),
                        FeatureType { aliases: aliases(n), bindings: bindings(n, "attributeBinding"), primitives },
                    );
                }
                "S100_FC_InformationType" => fc.information.push(text(n, "code")),
                "S100_FC_InformationAssociation" => fc.info_assocs.push(text(n, "code")),
                "S100_FC_FeatureAssociation" => fc.feature_assocs.push(text(n, "code")),
                "S100_FC_Role" => fc.roles.push(text(n, "code")),
                _ => {}
            }
        }
        anyhow::ensure!(!fc.features.is_empty(), "no feature types in the feature catalogue");
        Ok(fc)
    }

    /// Paths to every simple attribute reachable from `bindings`, as
    /// (complex attribute chain, simple attribute code). Shorter paths first.
    pub fn attr_paths(&self, bindings: &[Binding]) -> Vec<(Vec<String>, String)> {
        let mut out = Vec::new();
        let mut queue: Vec<(Vec<String>, &[Binding])> = vec![(Vec::new(), bindings)];
        while !queue.is_empty() {
            let mut next = Vec::new();
            for (path, bs) in queue {
                for b in bs {
                    if self.simple.contains_key(&b.attr) {
                        out.push((path.clone(), b.attr.clone()));
                    } else if let Some(c) = self.complex.get(&b.attr) {
                        if path.len() < 4 && !path.contains(&b.attr) {
                            let mut p = path.clone();
                            p.push(b.attr.clone());
                            next.push((p, c.bindings.as_slice()));
                        }
                    }
                }
            }
            queue = next;
        }
        out
    }
}
