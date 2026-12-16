//! CTC Greedy Decoder, Vocab parser, and chunk overlap stitching for GigaAM / CTC models.

use std::collections::HashMap;

// Only the repeated Piece messages of the pinned SentencePiece ModelProto are
// needed for decoding. Skip scores, trainer configuration and normalizer data.
pub(crate) fn sentence_pieces(mut bytes: &[u8]) -> anyhow::Result<HashMap<usize, String>> {
    fn field<'a>(input: &mut &'a [u8]) -> anyhow::Result<&'a [u8]> {
        let mut len = 0;
        for shift in (0..28).step_by(7) {
            let (&byte, rest) = input
                .split_first()
                .ok_or_else(|| anyhow::anyhow!("Truncated tokenizer"))?;
            *input = rest;
            len |= usize::from(byte & 127) << shift;
            if byte < 128 {
                let (data, tail) = input
                    .split_at_checked(len)
                    .ok_or_else(|| anyhow::anyhow!("Invalid piece length"))?;
                *input = tail;
                return Ok(data);
            }
        }
        anyhow::bail!("Invalid tokenizer length")
    }
    let mut vocab = HashMap::new();
    while let Some(mut data) = bytes.strip_prefix(&[10]) {
        let piece = field(&mut data)?;
        let mut inner = piece
            .strip_prefix(&[10])
            .ok_or_else(|| anyhow::anyhow!("Missing piece"))?;
        let token = std::str::from_utf8(field(&mut inner)?)?;
        vocab.insert(vocab.len(), token.to_owned());
        bytes = data;
    }
    anyhow::ensure!(vocab.len() > 1, "Invalid tokenizer");
    Ok(vocab)
}

pub const BLANK_ID: usize = 256;

/// Parses a GigaAM vocabulary file (format: "token id" per line)
pub fn parse_vocab(content: &str) -> HashMap<usize, String> {
    let mut vocab = HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sep) = line.rfind(' ') {
            let token = &line[..sep];
            if let Ok(id) = line[sep + 1..].parse::<usize>() {
                vocab.insert(id, token.to_string());
            }
        }
    }
    vocab
}

/// CTC Greedy Decode:
/// per-frame argmax -> collapse repeated consecutive tokens -> drop blank (256) -> assemble tokens -> replace '▁' with space
pub fn ctc_greedy_decode(
    logits: &[f32],
    frames: usize,
    classes: usize,
    vocab: &HashMap<usize, String>,
) -> String {
    ctc_greedy_decode_with_blank(logits, frames, classes, vocab, BLANK_ID)
}

pub(crate) fn ctc_greedy_decode_with_blank(
    logits: &[f32],
    frames: usize,
    classes: usize,
    vocab: &HashMap<usize, String>,
    blank: usize,
) -> String {
    let mut text = String::new();
    let mut prev = None;

    for t in 0..frames {
        let offset = t * classes;
        let mut best_class = 0;
        let mut best_val = f32::MIN;

        for c in 0..classes {
            let val = logits[offset + c];
            if val > best_val {
                best_val = val;
                best_class = c;
            }
        }

        if Some(best_class) != prev {
            if best_class != blank {
                if let Some(tok) = vocab.get(&best_class) {
                    if tok != "<unk>" {
                        text.push_str(tok);
                    }
                }
            }
            prev = Some(best_class);
        }
    }

    text.replace('▁', " ").trim().to_string()
}

/// Compares two words with fuzzy tolerance (80% character agreement)
pub fn same_word(a: &str, b: &str) -> bool {
    let a_clean: String = a.chars().filter(|c| c.is_alphanumeric()).collect();
    let b_clean: String = b.chars().filter(|c| c.is_alphanumeric()).collect();

    if a_clean.eq_ignore_ascii_case(&b_clean) {
        return true;
    }

    let a_len = a_clean.chars().count();
    let b_len = b_clean.chars().count();
    if (a_len as isize - b_len as isize).abs() > 2 {
        return false;
    }

    let min_len = a_len.min(b_len);
    if min_len < 4 {
        return false;
    }

    let common: usize = a_clean
        .to_lowercase()
        .chars()
        .zip(b_clean.to_lowercase().chars())
        .filter(|(ca, cb)| ca == cb)
        .count();

    (common as f32 / min_len as f32) >= 0.8
}

/// Joins two adjacent chunk transcripts, removing duplicated words at the overlap seam
pub fn stitch_overlap(prev: &str, next: &str) -> String {
    let prev = prev.trim();
    let next = next.trim();

    if prev.is_empty() {
        return next.to_string();
    }
    if next.is_empty() {
        return prev.to_string();
    }

    let pw: Vec<&str> = prev.split_whitespace().collect();
    let nw: Vec<&str> = next.split_whitespace().collect();

    if pw.is_empty() {
        return next.to_string();
    }
    if nw.is_empty() {
        return prev.to_string();
    }

    let max_k = pw.len().min(nw.len()).min(12);

    for k in (1..=max_k).rev() {
        let mut misses = 0;
        let mut miss_at = 0;

        for i in 0..k {
            let prev_word = pw[pw.len() - k + i];
            let next_word = nw[i];
            if !same_word(prev_word, next_word) {
                misses += 1;
                miss_at = i;
            }
        }

        let is_match = misses == 0 || (misses == 1 && k >= 4 && miss_at < k - 1);
        if is_match {
            let rest = nw[k..].join(" ");
            return if rest.is_empty() {
                prev.to_string()
            } else {
                format!("{} {}", prev, rest)
            };
        }
    }

    // Fallback: check if the last word of prev was cut in half by the window
    if pw.len() > 1 {
        let trimmed_pw = &pw[..pw.len() - 1];
        let max_k2 = trimmed_pw.len().min(nw.len()).min(12);
        for k in (1..=max_k2).rev() {
            let mut matches = true;
            for i in 0..k {
                if !same_word(trimmed_pw[trimmed_pw.len() - k + i], nw[i]) {
                    matches = false;
                    break;
                }
            }
            if matches {
                let rest = nw[k..].join(" ");
                let base = trimmed_pw.join(" ");
                return if rest.is_empty() {
                    base
                } else {
                    format!("{} {}", base, rest)
                };
            }
        }
    }

    format!("{} {}", prev, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_vocab() {
        let raw = "<unk> 0\n▁привет 1\n▁мир 2\n<blank> 256\n";
        let vocab = parse_vocab(raw);
        assert_eq!(vocab.get(&0).unwrap(), "<unk>");
        assert_eq!(vocab.get(&1).unwrap(), "▁привет");
        assert_eq!(vocab.get(&2).unwrap(), "▁мир");
    }

    #[test]
    fn test_ctc_greedy_decode() {
        let mut vocab = HashMap::new();
        vocab.insert(1, "▁при".to_string());
        vocab.insert(2, "вет".to_string());
        vocab.insert(256, "<blank>".to_string());

        let classes = 300;
        let frames = 5;
        let mut logits = vec![0.0f32; frames * classes];

        // Frame 0: token 1 ("▁при")
        logits[1] = 10.0;
        // Frame 1: repeat token 1 -> should collapse
        logits[classes + 1] = 10.0;
        // Frame 2: blank token 256 -> should be dropped
        logits[2 * classes + 256] = 10.0;
        // Frame 3: token 2 ("вет")
        logits[3 * classes + 2] = 10.0;
        // Frame 4: blank token 256
        logits[4 * classes + 256] = 10.0;

        let decoded = ctc_greedy_decode(&logits, frames, classes, &vocab);
        assert_eq!(decoded, "привет");
    }

    #[test]
    fn test_stitch_overlap() {
        let p1 = "сегодня прекрасная погода в";
        let p2 = "погода в нашем любимом городе";
        let joined = stitch_overlap(p1, p2);
        assert_eq!(joined, "сегодня прекрасная погода в нашем любимом городе");

        let single = stitch_overlap("только первая часть", "");
        assert_eq!(single, "только первая часть");

        let no_overlap = stitch_overlap("первая мысль", "вторая мысль");
        assert_eq!(no_overlap, "первая мысль вторая мысль");
    }
}
