//! Place-name index with fuzzy matching.
//!
//! Names come from every feature with an `OBJNAM` (islands and places, sea
//! areas, beacons, buoys, lighthouses, bridges…). Matching is case- and
//! accent-insensitive (`ingaro` finds `Ingarö`), accepts subsequences
//! (`sndhmn` finds `Sandhamn`) and, as a fallback, one or two typos.

/// A named feature, in world units.
pub struct Place {
    pub name: String,
    pub kind: &'static str,
    pub pos: [f32; 2],
}

/// Human name for the S-57 layer a place came from.
pub fn kind_of(layer: &str) -> &'static str {
    match layer {
        "LNDRGN_POINT" | "LNDRGN" => "Place",
        "SEAARE_POINT" | "SEAARE" => "Sea area",
        "BEACONS" => "Beacon",
        "BOYS" => "Buoy",
        "LIGHTHOUSES" => "Lighthouse",
        "LIGHTS" => "Light",
        "BRIDGE" | "BRIDGE_POINT" => "Bridge",
        "LNDMRK" => "Landmark",
        "BUISGL" => "Building",
        "SLCONS" => "Shoreline construction",
        "BERTHS" => "Berth",
        "RDOCAL" => "Calling-in point",
        "HRBFAC" | "HRBARE" => "Harbour",
        "SMCFAC" => "Small craft facility",
        "MORFAC" => "Mooring",
        "FAIRWY" => "Fairway",
        "RESARE" | "RESARE_POINT" | "RESARE_LINE" => "Restricted area",
        _ => "Feature",
    }
}

pub struct Index {
    pub places: Vec<Place>,
    keys: Vec<Vec<char>>,
}

/// Lower-case and strip diacritics so `Ö`, `ö` and `o` compare equal.
pub fn fold(s: &str) -> Vec<char> {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'å' | 'ä' | 'à' | 'á' | 'â' | 'ã' | 'æ' => 'a',
            'ö' | 'ø' | 'ò' | 'ó' | 'ô' | 'õ' => 'o',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'ü' | 'ù' | 'ú' | 'û' => 'u',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ç' => 'c',
            'ñ' => 'n',
            'ß' => 's',
            c => c,
        })
        .collect()
}

impl Index {
    /// Builds the index, merging duplicates: the same name and kind within
    /// `merge_dist` world units is one place (features repeat across tile
    /// boundaries and zoom levels).
    pub fn build(mut places: Vec<Place>, merge_dist: f32) -> Index {
        places.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
        let mut out: Vec<Place> = Vec::with_capacity(places.len());
        let mut group_start = 0;
        for p in places {
            if out.last().is_none_or(|l: &Place| l.kind != p.kind || l.name != p.name) {
                group_start = out.len();
            }
            let d2 = merge_dist * merge_dist;
            let dup = out[group_start..].iter().any(|q| {
                let (dx, dy) = (q.pos[0] - p.pos[0], q.pos[1] - p.pos[1]);
                dx * dx + dy * dy < d2
            });
            if !dup {
                out.push(p);
            }
        }
        let keys = out.iter().map(|p| fold(&p.name)).collect();
        Index { places: out, keys }
    }

    /// Closest place within `max_dist` world units, preferring places and
    /// sea areas over buoys and beacons.
    pub fn nearest(&self, pos: [f32; 2], max_dist: f32) -> Option<&Place> {
        self.places
            .iter()
            .filter(|p| matches!(p.kind, "Place" | "Sea area" | "Harbour" | "Lighthouse"))
            .map(|p| (p, (p.pos[0] - pos[0]).hypot(p.pos[1] - pos[1])))
            .filter(|(_, d)| *d <= max_dist)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(p, _)| p)
    }

    pub fn len(&self) -> usize {
        self.places.len()
    }

    /// Best matches for `query`, highest score first. `near` breaks ties in
    /// favour of places closer to the view.
    pub fn search(&self, query: &str, near: [f32; 2], limit: usize) -> Vec<usize> {
        let q: Vec<char> = fold(query.trim()).into_iter().filter(|c| !c.is_whitespace()).collect();
        if q.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(i32, f32, usize)> = self
            .keys
            .iter()
            .enumerate()
            .filter_map(|(i, k)| {
                let s = score(&q, k)?;
                let p = self.places[i].pos;
                let d = (p[0] - near[0]).hypot(p[1] - near[1]);
                Some((s, d, i))
            })
            .collect();
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.total_cmp(&b.1)));
        hits.truncate(limit);
        hits.into_iter().map(|h| h.2).collect()
    }
}

/// Fuzzy score of query `q` against candidate `c` (both folded), or None if
/// they don't match. Spaces in the candidate are skipped by the query.
pub fn score(q: &[char], c: &[char]) -> Option<i32> {
    if let Some(s) = subsequence_score(q, c) {
        return Some(s + 1000);
    }
    // Typo tolerance: best substring of `c` within edit distance k of `q`.
    let k = match q.len() {
        0..=3 => return None,
        4..=7 => 1,
        _ => 2,
    };
    let d = substring_distance(q, c)?;
    (d <= k).then(|| 500 - 100 * d as i32 - (c.len() as i32 - q.len() as i32).abs())
}

fn is_boundary(c: &[char], i: usize) -> bool {
    i == 0 || !c[i - 1].is_alphanumeric()
}

/// fzf-style scoring: every query char must appear in order. Rewards
/// consecutive runs, matches at word starts, a prefix match and short
/// candidates; penalises gaps. Uses DP so the best alignment is found.
fn subsequence_score(q: &[char], c: &[char]) -> Option<i32> {
    let (n, m) = (q.len(), c.len());
    if n > m {
        return None;
    }
    const NEG: i32 = i32::MIN / 4;
    // best[j]: best score with q[..i] matched and q[i-1] matched at c[j].
    let mut prev = vec![NEG; m];
    for (i, &qc) in q.iter().enumerate() {
        let mut cur = vec![NEG; m];
        // Running best over prev[..j] adjusted for gap length.
        let mut run_best = NEG; // max over k<j of prev[k] + k
        for j in 0..m {
            if j > 0 && prev[j - 1] > NEG {
                run_best = run_best.max(prev[j - 1] + (j as i32 - 1));
            }
            if c[j] != qc {
                continue;
            }
            let mut bonus = 16;
            if is_boundary(c, j) {
                bonus += 10;
            }
            if i == 0 {
                // Leading unmatched chars cost a little; a prefix is best.
                // Starting at a later word costs little; mid-word costs more.
                let lead = if j == 0 {
                    15
                } else if is_boundary(c, j) {
                    -1
                } else {
                    -(j as i32).min(10)
                };
                cur[j] = bonus + lead;
            } else {
                let mut best = NEG;
                if j > 0 && prev[j - 1] > NEG {
                    best = prev[j - 1] + 12; // consecutive
                }
                if run_best > NEG {
                    // From q[i-1] at c[k]: -2, and -1 per skipped char (j-k-1).
                    best = best.max(run_best - (j as i32 - 1) - 2);
                }
                if best > NEG {
                    cur[j] = best + bonus;
                }
            }
        }
        prev = cur;
    }
    let best = prev.into_iter().max()?;
    (best > NEG).then(|| {
        let exact = (n == m) as i32 * 40;
        best + exact - (m as i32 - n as i32).min(20)
    })
}

/// Smallest edit distance between `q` and any substring of `c` (Sellers).
fn substring_distance(q: &[char], c: &[char]) -> Option<usize> {
    let n = q.len();
    let mut col: Vec<usize> = (0..=n).collect();
    let mut best = col[n];
    for &cc in c {
        let mut diag = col[0];
        col[0] = 0; // free start anywhere in c
        for i in 1..=n {
            let up = col[i];
            col[i] = (diag + (q[i - 1] != cc) as usize).min(col[i - 1] + 1).min(up + 1);
            diag = up;
        }
        best = best.min(col[n]);
    }
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, c: &str) -> Option<i32> {
        let q: Vec<char> = fold(q).into_iter().filter(|c| !c.is_whitespace()).collect();
        score(&q, &fold(c))
    }

    #[test]
    fn matching() {
        assert!(s("ingaro", "Ingarö").is_some());
        assert!(s("sndhmn", "Sandhamn").is_some());
        assert!(s("sandhamm", "Sandhamn").is_some()); // typo
        assert!(s("xyz", "Sandhamn").is_none());
        // Prefix beats a scattered match; exact beats prefix.
        assert!(s("sand", "Sandhamn") > s("sand", "Stora Sandön"));
        assert!(s("sand", "Stora Sandön") > s("sand", "Svartsöland"));
        assert!(s("ekoren", "Ekören") > s("ekoren", "Ekörens fyr"));
        // Word-start match.
        assert!(s("ssand", "Stora Sandön").is_some());
    }

    #[test]
    fn dedupes() {
        let p = |n: &str, x: f32| Place { name: n.into(), kind: "Place", pos: [x, 0.0] };
        let idx = Index::build(vec![p("A", 0.0), p("A", 10.0), p("A", 5000.0), p("B", 0.0)], 100.0);
        assert_eq!(idx.len(), 3);
    }
}
