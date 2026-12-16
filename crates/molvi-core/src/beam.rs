//! Prefix beam search for the character-level GigaAM v4 E2E head.
use std::collections::{BTreeMap, HashMap};
const NEG: f32 = f32::NEG_INFINITY;
fn add(a: f32, b: f32) -> f32 {
    if a == NEG {
        return b;
    }
    if b == NEG {
        return a;
    }
    a.max(b) + (-(a - b).abs()).exp().ln_1p()
}
#[derive(Default)]
struct Node {
    edges: HashMap<char, usize>,
    end: bool,
}
struct Graph(Vec<Node>);
impl Graph {
    fn new(dictionary: &str) -> Self {
        let mut nodes = vec![Node::default()];
        for (src, dst) in crate::term_fix::parse_vocabulary(dictionary)
            .into_iter()
            .take(2048)
        {
            for term in [src, dst] {
                let term = term
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                if !(4..=64).contains(&term.chars().count())
                    || !term
                        .chars()
                        .all(|c| c.is_alphabetic() || c == ' ' || c == '-')
                {
                    continue;
                }
                let mut i = 0;
                for ch in term.chars() {
                    let next = nodes.len();
                    i = *nodes[i].edges.entry(ch).or_insert(next);
                    if i == next {
                        nodes.push(Node::default())
                    }
                }
                nodes[i].end = true;
            }
        }
        Self(nodes)
    }
    // A separate CTC Viterbi pass through the dictionary trie. Start a new
    // path at each frame and discard paths far below the greedy alignment.
    // Key by (node, previous label), since blank separates repeated letters.
    fn spot(&mut self, logp: &[f32], classes: usize, blank: usize, tokens: &[Option<char>]) {
        if self.0.len() == 1 {
            return;
        }
        let mut found = vec![false; self.0.len()];
        let mut paths = BTreeMap::new();
        for row in logp.chunks_exact(classes) {
            let best = row.iter().copied().fold(NEG, f32::max);
            let mut next = BTreeMap::<(usize, usize), f32>::new();
            paths.insert((0, blank), 0.0f32);
            for (id, &log) in row.iter().enumerate().filter(|(_, v)| **v >= best - 3.0) {
                let ch = tokens[id].and_then(|c| c.to_lowercase().next());
                for (&(node, prev), &mass) in &paths {
                    let score = mass + (log - best);
                    if score < -3.0 {
                        continue;
                    }
                    let dest = if id == blank || id == prev {
                        node
                    } else if let Some(&v) = ch.and_then(|c| self.0[node].edges.get(&c)) {
                        v
                    } else {
                        continue;
                    };
                    if dest == 0 {
                        continue;
                    }
                    if self.0[dest].end {
                        found[dest] = true;
                    }
                    let entry = next.entry((dest, id)).or_insert(NEG);
                    *entry = entry.max(score);
                }
            }
            if next.len() > 128 {
                let mut top: Vec<_> = next.into_iter().collect();
                top.sort_by(|a, b| b.1.total_cmp(&a.1));
                next = top.into_iter().take(128).collect();
            }
            paths = next;
        }
        // Trie children always follow their parent. Drop every prefix that
        // failed to reach a complete word supported by the audio.
        for i in (0..self.0.len()).rev() {
            let node = &mut self.0[i];
            node.end &= found[i];
            node.edges.retain(|_, child| found[*child]);
            found[i] |= !node.edges.is_empty();
        }
        if !found[0] {
            self.0.truncate(1);
        }
    }
    // Only score a whole spoken term at a word boundary. Prefix credits are
    // temporary and disappear when the hypothesis diverges.
    fn score(&self, text: &str, final_frame: bool) -> f32 {
        if self.0.len() == 1 {
            return 0.;
        }
        let mut score = 0.;
        let mut start = true;
        let mut active = Vec::new();
        for ch in text.chars().flat_map(char::to_lowercase) {
            let boundary = !ch.is_alphanumeric() && ch != '-';
            if boundary && active.iter().any(|&i: &usize| self.0[i].end) {
                score += 1.2;
                active.clear()
            }
            if start && !boundary {
                active.push(0)
            }
            active.retain_mut(|i| {
                if let Some(next) = self.0[*i].edges.get(&ch) {
                    *i = *next;
                    true
                } else {
                    false
                }
            });
            start = boundary;
        }
        if active.iter().any(|&i| self.0[i].end) {
            score += 1.2
        } else if !final_frame && !active.is_empty() {
            score += 0.24
        }
        score
    }
}
#[derive(Clone, Copy)]
struct Mass {
    blank: f32,
    label: f32,
}
impl Default for Mass {
    fn default() -> Self {
        Self {
            blank: NEG,
            label: NEG,
        }
    }
}
impl Mass {
    fn total(self) -> f32 {
        add(self.blank, self.label)
    }
}
#[cfg(test)]
fn decode(
    logp: &[f32],
    classes: usize,
    vocab: &HashMap<usize, String>,
    blank: usize,
    terms: &str,
) -> String {
    decode_with_lm(logp, classes, vocab, blank, terms, None).unwrap()
}
pub(crate) fn decode_with_lm(
    logp: &[f32],
    classes: usize,
    vocab: &HashMap<usize, String>,
    blank: usize,
    terms: &str,
    lm: Option<&crate::speech_quality::LanguageModel>,
) -> anyhow::Result<String> {
    let mut graph = Graph::new(terms);
    let tokens: Vec<_> = (0..classes)
        .map(|id| {
            vocab
                .get(&id)
                .and_then(|v| v.chars().next())
                .map(|ch| if ch == '▁' { ' ' } else { ch })
        })
        .collect();
    graph.spot(logp, classes, blank, &tokens);
    let mut beam = vec![(
        String::new(),
        Mass {
            blank: 0.,
            label: NEG,
        },
        0.,
    )];
    for (t, row) in logp.chunks_exact(classes).enumerate() {
        let best = row.iter().copied().fold(NEG, f32::max);
        let mut ids: Vec<_> = (0..classes)
            .filter(|&i| i != blank && row[i] >= best - 9. && tokens[i].is_some())
            .collect();
        ids.sort_by(|&a, &b| row[b].total_cmp(&row[a]));
        ids.truncate(8);
        let mut next = BTreeMap::<String, Mass>::new();
        for (prefix, m, _) in beam {
            let stay = next.entry(prefix.clone()).or_default();
            stay.blank = add(stay.blank, m.total() + row[blank]);
            for &id in &ids {
                let ch = tokens[id].unwrap();
                let from = if prefix.ends_with(ch) {
                    let stay = next.get_mut(&prefix).unwrap();
                    stay.label = add(stay.label, m.label + row[id]);
                    m.blank
                } else {
                    m.total()
                };
                if from == NEG {
                    continue;
                }
                let mut extended = prefix.clone();
                extended.push(ch);
                let entry = next.entry(extended).or_default();
                entry.label = add(entry.label, from + row[id]);
            }
        }
        beam = next
            .into_iter()
            .map(|(s, m)| {
                let score = m.total() + graph.score(&s, (t + 1) * classes == logp.len());
                (s, m, score)
            })
            .collect();
        beam.sort_by(|a, b| b.2.total_cmp(&a.2));
        beam.truncate(8);
    }
    let index = if let Some(lm) = lm {
        let candidates = beam
            .iter()
            .map(|(s, _, score)| (s.clone(), *score))
            .collect::<Vec<_>>();
        lm.choose(&candidates)?
    } else {
        0
    };
    Ok(beam[index].0.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spotter_requires_blank_between_identical_letters() {
        let mut g = Graph::new("ааба");
        let tokens = [Some('а'), Some('б'), None];
        let a = [0., -50., -50.];
        let b = [-50., 0., -50.];
        let blank = [-50., -50., 0.];
        g.spot(&[a, a, b, a].concat(), 3, 2, &tokens);
        assert_eq!(g.score("ааба", true), 0.);
        let mut g = Graph::new("ааба");
        g.spot(&[a, blank, a, b, a].concat(), 3, 2, &tokens);
        assert!(g.score("ааба", true) > 0.);
    }
    #[test]
    fn collapse_and_blank() {
        let v = HashMap::from([(0, "а".into())]);
        assert_eq!(
            decode(&[0., -50., 0., -50., -50., 0., 0., -50.], 2, &v, 1, ""),
            "аа"
        );
        assert_eq!(
            decode(
                &[0.4f32.ln(), 0.6f32.ln(), 0.4f32.ln(), 0.6f32.ln()],
                2,
                &v,
                1,
                ""
            ),
            "а"
        );
    }
    #[test]
    fn context_resolves_close_choice_but_cannot_create_a_word() {
        let v = HashMap::from([(0, "а".into()), (1, "б".into()), (2, "в".into())]);
        let p = [
            0., -30., -30., -30., -30., 0., -30., -30., 0., -30., -30., -30., -30., -0.5, -0.9,
            -30.,
        ];
        assert_eq!(decode(&p, 4, &v, 3, ""), "абаб");
        assert_eq!(decode(&p, 4, &v, 3, "абав => Name"), "абав");
        assert_eq!(decode(&p, 4, &v, 3, "Вавилон"), "абаб");
        assert_eq!(Graph::new("абав").score("абава", true), 0.);
    }
}
