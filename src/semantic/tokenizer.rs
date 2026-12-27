use anyhow::{anyhow, Context, Result};
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

/// Tokenized model input ready for ONNX Runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedInput {
    pub input_ids: Vec<i64>,
    pub attention_mask: Vec<i64>,
    pub token_type_ids: Vec<i64>,
}

enum ModelKind {
    WordPiece {
        vocab: HashMap<String, i64>,
        unk_id: i64,
        continuing_prefix: String,
        max_chars_per_word: usize,
        lowercase: bool,
        handle_chinese_chars: bool,
    },
    Bpe {
        vocab: HashMap<String, i64>,
        merges: HashMap<(String, String), usize>,
        unk_id: i64,
        byte_fallback: bool,
        metaspace: bool,
        add_prefix_space: bool,
    },
    Unigram {
        pieces: HashMap<String, (i64, f64)>,
        max_piece_len: usize,
        unk_id: i64,
        metaspace: bool,
    },
}

/// Pure-Rust HuggingFace `tokenizer.json` encoder (zero C/C++ dependencies).
/// Supports WordPiece (BAAI/bge-small-zh-v1.5), SentencePiece/Gemma2 BPE (mmBERT-small),
/// and Unigram SentencePiece models.
pub struct HfTokenizer {
    model: ModelKind,
    special_tokens: Vec<(String, i64)>,
    bos_id: Option<i64>,
    eos_id: Option<i64>,
    pad_id: i64,
    max_len: usize,
}

impl HfTokenizer {
    pub fn from_file(path: &Path, max_len: usize) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read tokenizer file {}", path.display()))?;
        Self::from_json_str(&raw, max_len)
    }

    pub fn from_json_str(raw: &str, max_len: usize) -> Result<Self> {
        let root: Value = serde_json::from_str(raw).context("invalid tokenizer.json")?;
        let model_val = root
            .get("model")
            .ok_or_else(|| anyhow!("tokenizer.json missing `model` object"))?;
        let model_type = model_val
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("WordPiece");

        let mut added_tokens: HashMap<String, i64> = HashMap::new();
        let mut special_tokens: Vec<(String, i64)> = Vec::new();
        if let Some(arr) = root.get("added_tokens").and_then(Value::as_array) {
            for item in arr {
                if let (Some(content), Some(id)) = (
                    item.get("content").and_then(Value::as_str),
                    item.get("id").and_then(Value::as_i64),
                ) {
                    added_tokens.insert(content.to_string(), id);
                    if item
                        .get("special")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        special_tokens.push((content.to_string(), id));
                    }
                }
            }
        }
        special_tokens.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

        let (bos_id, eos_id) = extract_template_special_ids(&root, &added_tokens);
        let normalizer = root.get("normalizer");
        let pre_tokenizer = root.get("pre_tokenizer");

        let model = match model_type {
            "WordPiece" => {
                let mut vocab = parse_vocab_map(model_val.get("vocab"))?;
                for (k, v) in &added_tokens {
                    vocab.entry(k.clone()).or_insert(*v);
                }
                let unk_token = model_val
                    .get("unk_token")
                    .and_then(Value::as_str)
                    .unwrap_or("[UNK]");
                let unk_id = vocab.get(unk_token).copied().unwrap_or(100);
                let continuing_prefix = model_val
                    .get("continuing_subword_prefix")
                    .and_then(Value::as_str)
                    .unwrap_or("##")
                    .to_string();
                let max_chars_per_word = model_val
                    .get("max_input_chars_per_word")
                    .and_then(Value::as_u64)
                    .unwrap_or(100) as usize;
                let lowercase = normalizer
                    .and_then(|n| n.get("lowercase"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let handle_chinese_chars = normalizer
                    .and_then(|n| n.get("handle_chinese_chars"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);

                ModelKind::WordPiece {
                    vocab,
                    unk_id,
                    continuing_prefix,
                    max_chars_per_word,
                    lowercase,
                    handle_chinese_chars,
                }
            }
            "BPE" => {
                let mut vocab = parse_vocab_map(model_val.get("vocab"))?;
                for (k, v) in &added_tokens {
                    vocab.entry(k.clone()).or_insert(*v);
                }
                let merges = parse_bpe_merges(model_val.get("merges"));
                let unk_token = model_val
                    .get("unk_token")
                    .and_then(Value::as_str)
                    .unwrap_or("<unk>");
                let unk_id = vocab
                    .get(unk_token)
                    .or_else(|| vocab.get("<unk>"))
                    .or_else(|| vocab.get("[UNK]"))
                    .copied()
                    .unwrap_or(3);
                let byte_fallback = model_val
                    .get("byte_fallback")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let (metaspace, add_prefix_space) =
                    detect_metaspace(normalizer, pre_tokenizer, &vocab);

                ModelKind::Bpe {
                    vocab,
                    merges,
                    unk_id,
                    byte_fallback,
                    metaspace,
                    add_prefix_space,
                }
            }
            "Unigram" => {
                let mut pieces: HashMap<String, (i64, f64)> = HashMap::new();
                let mut max_piece_len = 1usize;
                if let Some(arr) = model_val.get("vocab").and_then(Value::as_array) {
                    for (idx, item) in arr.iter().enumerate() {
                        if let Some(pair) = item.as_array() {
                            if let (Some(tok), Some(score)) = (
                                pair.first().and_then(Value::as_str),
                                pair.get(1).and_then(Value::as_f64),
                            ) {
                                max_piece_len = max_piece_len.max(tok.len());
                                pieces.insert(tok.to_string(), (idx as i64, score));
                            }
                        }
                    }
                }
                let unk_id = model_val.get("unk_id").and_then(Value::as_i64).unwrap_or(0);
                let metaspace = pieces.keys().any(|k| k.contains('\u{2581}'));

                ModelKind::Unigram {
                    pieces,
                    max_piece_len,
                    unk_id,
                    metaspace,
                }
            }
            other => return Err(anyhow!("unsupported tokenizer model type: {other}")),
        };

        // Fallback default BOS/EOS if post_processor wasn't explicit
        let (final_bos, final_eos) = match (&model, bos_id, eos_id) {
            (ModelKind::WordPiece { vocab, .. }, None, None) => {
                (vocab.get("[CLS]").copied(), vocab.get("[SEP]").copied())
            }
            (ModelKind::Bpe { vocab, .. }, None, None) => (
                vocab
                    .get("<bos>")
                    .or_else(|| vocab.get("[CLS]"))
                    .or_else(|| vocab.get("<s>"))
                    .copied(),
                vocab
                    .get("<eos>")
                    .or_else(|| vocab.get("[SEP]"))
                    .or_else(|| vocab.get("</s>"))
                    .copied(),
            ),
            _ => (bos_id, eos_id),
        };

        let pad_id = added_tokens
            .get("[PAD]")
            .or_else(|| added_tokens.get("<pad>"))
            .copied()
            .unwrap_or(0);

        Ok(Self {
            model,
            special_tokens,
            bos_id: final_bos,
            eos_id: final_eos,
            pad_id,
            max_len: max_len.max(8),
        })
    }

    pub fn cls_token_id(&self) -> i64 {
        self.bos_id.unwrap_or(101)
    }

    pub fn sep_token_id(&self) -> i64 {
        self.eos_id.unwrap_or(102)
    }

    pub fn pad_token_id(&self) -> i64 {
        self.pad_id
    }

    /// Equivalent to HuggingFace `tokenizer.encode(text, add_special_tokens=False).ids`.
    pub fn encode_content_ids(&self, text: &str) -> Vec<i64> {
        match &self.model {
            ModelKind::WordPiece {
                vocab,
                unk_id,
                continuing_prefix,
                max_chars_per_word,
                lowercase,
                handle_chinese_chars,
            } => encode_wordpiece_with_specials(
                text,
                &self.special_tokens,
                vocab,
                *unk_id,
                continuing_prefix,
                *max_chars_per_word,
                *lowercase,
                *handle_chinese_chars,
            ),
            ModelKind::Bpe {
                vocab,
                merges,
                unk_id,
                byte_fallback,
                metaspace,
                add_prefix_space,
            } => encode_bpe(
                text,
                vocab,
                merges,
                *unk_id,
                *byte_fallback,
                *metaspace,
                *add_prefix_space,
            ),
            ModelKind::Unigram {
                pieces,
                max_piece_len,
                unk_id,
                metaspace,
            } => encode_unigram(text, pieces, *max_piece_len, *unk_id, *metaspace),
        }
    }

    pub fn encode(&self, text: &str) -> EncodedInput {
        let mut core_ids = self.encode_content_ids(text);

        let reserved = usize::from(self.bos_id.is_some()) + usize::from(self.eos_id.is_some());
        let budget = self.max_len.saturating_sub(reserved);
        if core_ids.len() > budget {
            core_ids.truncate(budget);
        }

        let mut input_ids = Vec::with_capacity(core_ids.len() + reserved);
        if let Some(bos) = self.bos_id {
            input_ids.push(bos);
        }
        input_ids.extend_from_slice(&core_ids);
        if let Some(eos) = self.eos_id {
            input_ids.push(eos);
        }
        if input_ids.is_empty() {
            input_ids.push(0);
        }

        let len = input_ids.len();
        EncodedInput {
            input_ids,
            attention_mask: vec![1; len],
            token_type_ids: vec![0; len],
        }
    }
}

fn parse_vocab_map(val: Option<&Value>) -> Result<HashMap<String, i64>> {
    let obj = val
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("tokenizer model missing `vocab` object"))?;
    let mut map = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        if let Some(id) = v.as_i64() {
            map.insert(k.clone(), id);
        }
    }
    Ok(map)
}

fn parse_bpe_merges(val: Option<&Value>) -> HashMap<(String, String), usize> {
    let mut map = HashMap::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return map;
    };
    map.reserve(arr.len());
    for (rank, entry) in arr.iter().enumerate() {
        if let Some(s) = entry.as_str() {
            if let Some((a, b)) = s.split_once(' ') {
                map.insert((a.to_string(), b.to_string()), rank);
            }
        } else if let Some(pair) = entry.as_array() {
            if let (Some(a), Some(b)) = (
                pair.first().and_then(Value::as_str),
                pair.get(1).and_then(Value::as_str),
            ) {
                map.insert((a.to_string(), b.to_string()), rank);
            }
        }
    }
    map
}

fn detect_metaspace(
    normalizer: Option<&Value>,
    pre_tokenizer: Option<&Value>,
    vocab: &HashMap<String, i64>,
) -> (bool, bool) {
    let norm_str = normalizer.map(|v| v.to_string()).unwrap_or_default();
    let pre_str = pre_tokenizer.map(|v| v.to_string()).unwrap_or_default();
    let has_metaspace = norm_str.contains('\u{2581}')
        || pre_str.contains("Metaspace")
        || pre_str.contains('\u{2581}')
        || vocab.contains_key("\u{2581}the")
        || vocab.contains_key("\u{2581}");
    let add_prefix = pre_str.contains("\"add_prefix_space\":true")
        || pre_str.contains("\"prepend_scheme\":\"always\"")
        || pre_str.contains("\"prepend_scheme\":\"first\"");
    (has_metaspace, add_prefix)
}

fn extract_template_special_ids(
    root: &Value,
    added_tokens: &HashMap<String, i64>,
) -> (Option<i64>, Option<i64>) {
    let Some(pp) = root.get("post_processor") else {
        return (None, None);
    };

    let special_map = pp.get("special_tokens").and_then(Value::as_object);
    let resolve_id = |name: &str| -> Option<i64> {
        if let Some(sm) = special_map {
            if let Some(id) = sm
                .get(name)
                .and_then(|v| v.get("ids"))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_i64)
            {
                return Some(id);
            }
        }
        added_tokens.get(name).copied()
    };

    // Handle `TemplateProcessing` (BERT / Gemma2 / mmBERT) or `Sequence` of processors
    let single = pp.get("single").and_then(Value::as_array).or_else(|| {
        pp.get("processors")
            .and_then(Value::as_array)
            .and_then(|list| {
                list.iter()
                    .find_map(|p| p.get("single").and_then(Value::as_array))
            })
    });

    let Some(items) = single else {
        return (None, None);
    };

    let mut bos = None;
    let mut eos = None;
    let mut seen_seq = false;
    for item in items {
        if item.get("Sequence").is_some() {
            seen_seq = true;
        } else if let Some(sp) = item.get("SpecialToken") {
            if let Some(name) = sp.get("id").and_then(Value::as_str) {
                let id = resolve_id(name);
                if !seen_seq && bos.is_none() {
                    bos = id;
                } else if seen_seq && eos.is_none() {
                    eos = id;
                }
            }
        }
    }
    (bos, eos)
}

// ==================== WORDPIECE (BGE / BERT) ====================

enum TextOrSpecial<'a> {
    Text(&'a str),
    Special(i64),
}

#[allow(clippy::too_many_arguments)]
fn encode_wordpiece_with_specials(
    text: &str,
    special_tokens: &[(String, i64)],
    vocab: &HashMap<String, i64>,
    unk_id: i64,
    continuing_prefix: &str,
    max_chars_per_word: usize,
    lowercase: bool,
    handle_chinese_chars: bool,
) -> Vec<i64> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut segments = vec![TextOrSpecial::Text(text)];
    for (sp, id) in special_tokens {
        if sp.is_empty() || !text.contains(sp.as_str()) {
            continue;
        }
        let mut next = Vec::with_capacity(segments.len() + 2);
        for seg in segments {
            match seg {
                TextOrSpecial::Special(sid) => next.push(TextOrSpecial::Special(sid)),
                TextOrSpecial::Text(s) => {
                    if !s.contains(sp.as_str()) {
                        next.push(TextOrSpecial::Text(s));
                    } else {
                        let parts: Vec<&str> = s.split(sp.as_str()).collect();
                        for (idx, p) in parts.iter().enumerate() {
                            if !p.is_empty() {
                                next.push(TextOrSpecial::Text(p));
                            }
                            if idx + 1 < parts.len() {
                                next.push(TextOrSpecial::Special(*id));
                            }
                        }
                    }
                }
            }
        }
        segments = next;
    }

    let mut out = Vec::new();
    for seg in segments {
        match seg {
            TextOrSpecial::Special(id) => out.push(id),
            TextOrSpecial::Text(s) => {
                out.extend(encode_wordpiece(
                    s,
                    vocab,
                    unk_id,
                    continuing_prefix,
                    max_chars_per_word,
                    lowercase,
                    handle_chinese_chars,
                ));
            }
        }
    }
    out
}

fn encode_wordpiece(
    text: &str,
    vocab: &HashMap<String, i64>,
    unk_id: i64,
    continuing_prefix: &str,
    max_chars_per_word: usize,
    lowercase: bool,
    handle_chinese_chars: bool,
) -> Vec<i64> {
    let pre_tokens = bert_pre_tokenize(text, lowercase, handle_chinese_chars);
    let mut ids = Vec::with_capacity(pre_tokens.len() * 2);

    for token in pre_tokens {
        let chars: Vec<char> = token.chars().collect();
        if chars.len() > max_chars_per_word {
            ids.push(unk_id);
            continue;
        }

        let mut start = 0usize;
        let mut sub_ids = Vec::new();
        let mut is_bad = false;

        while start < chars.len() {
            let mut end = chars.len();
            let mut found = None;
            while start < end {
                let piece: String = chars[start..end].iter().collect();
                let candidate = if start > 0 {
                    format!("{continuing_prefix}{piece}")
                } else {
                    piece
                };
                if let Some(&id) = vocab.get(&candidate) {
                    found = Some(id);
                    break;
                }
                end -= 1;
            }
            if let Some(id) = found {
                sub_ids.push(id);
                start = end;
            } else {
                is_bad = true;
                break;
            }
        }

        if is_bad {
            ids.push(unk_id);
        } else {
            ids.extend_from_slice(&sub_ids);
        }
    }

    ids
}

fn bert_pre_tokenize(text: &str, lowercase: bool, handle_chinese_chars: bool) -> Vec<String> {
    let mut spaced = String::with_capacity(text.len() + 32);
    for ch in text.chars() {
        if ch == '\0' || ch == '\u{FFFD}' || is_bert_control(ch) {
            continue;
        }
        if is_bert_whitespace(ch) {
            spaced.push(' ');
            continue;
        }
        if handle_chinese_chars && is_cjk_char(ch) {
            spaced.push(' ');
            spaced.push(ch);
            spaced.push(' ');
        } else if is_bert_punctuation(ch) {
            spaced.push(' ');
            spaced.push(ch);
            spaced.push(' ');
        } else if lowercase {
            for lc in ch.to_lowercase() {
                spaced.push(lc);
            }
        } else {
            spaced.push(ch);
        }
    }

    spaced
        .split(' ')
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn is_bert_whitespace(ch: char) -> bool {
    if matches!(ch, ' ' | '\t' | '\n' | '\r') {
        return true;
    }
    // Unicode Zs (Space_Separator); note U+0085 / U+2028 / U+2029 are NOT Zs in BertNormalizer!
    matches!(
        ch as u32,
        0x00A0 | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000
    )
}

fn is_bert_control(ch: char) -> bool {
    if matches!(ch, '\t' | '\n' | '\r') {
        return false;
    }
    if ch.is_control() {
        return true;
    }
    // Common Unicode Cf (Format) characters stripped by BertNormalizer
    static CTRL_CF_RE: OnceLock<Regex> = OnceLock::new();
    if ch.is_ascii() {
        return false;
    }
    let re = CTRL_CF_RE.get_or_init(|| Regex::new(r"^[\p{Cc}\p{Cf}\p{Co}]$").unwrap());
    let mut buf = [0u8; 4];
    re.is_match(ch.encode_utf8(&mut buf))
}

fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0xF900..=0xFAFF
            | 0x2F800..=0x2FA1F
    )
}

fn is_bert_punctuation(ch: char) -> bool {
    let cp = ch as u32;
    if cp < 128 {
        return matches!(cp, 33..=47 | 58..=64 | 91..=96 | 123..=126);
    }
    static PUNCT_RE: OnceLock<Regex> = OnceLock::new();
    let re = PUNCT_RE.get_or_init(|| Regex::new(r"^\p{P}$").unwrap());
    let mut buf = [0u8; 4];
    re.is_match(ch.encode_utf8(&mut buf))
}

// ==================== BPE (Gemma 2 / mmBERT) ====================

fn encode_bpe(
    text: &str,
    vocab: &HashMap<String, i64>,
    merges: &HashMap<(String, String), usize>,
    unk_id: i64,
    byte_fallback: bool,
    metaspace: bool,
    add_prefix_space: bool,
) -> Vec<i64> {
    if text.is_empty() {
        return Vec::new();
    }

    let normalized = if metaspace {
        let replaced = text.replace(' ', "\u{2581}");
        if add_prefix_space && !replaced.starts_with('\u{2581}') {
            format!("\u{2581}{replaced}")
        } else {
            replaced
        }
    } else {
        text.to_string()
    };

    // Split into manageable chunks on metaspace boundaries / newlines to keep BPE O(n) fast
    let chunks = split_bpe_chunks(&normalized, metaspace);
    let mut ids = Vec::with_capacity(chunks.len() * 2);

    for chunk in chunks {
        if chunk.is_empty() {
            continue;
        }
        // Fast path: whole chunk directly in vocab
        if let Some(&id) = vocab.get(&chunk) {
            ids.push(id);
            continue;
        }

        let mut symbols: Vec<String> = chunk.chars().map(|c| c.to_string()).collect();
        if symbols.len() > 1 && !merges.is_empty() {
            loop {
                let mut best_rank = usize::MAX;
                let mut best_idx = None;
                for i in 0..(symbols.len() - 1) {
                    if let Some(&rank) = merges.get(&(symbols[i].clone(), symbols[i + 1].clone())) {
                        if rank < best_rank {
                            best_rank = rank;
                            best_idx = Some(i);
                        }
                    }
                }
                let Some(idx) = best_idx else {
                    break;
                };
                let merged = format!("{}{}", symbols[idx], symbols[idx + 1]);
                symbols[idx] = merged;
                symbols.remove(idx + 1);
                if symbols.len() <= 1 {
                    break;
                }
            }
        }

        for sym in symbols {
            if let Some(&id) = vocab.get(&sym) {
                ids.push(id);
            } else if byte_fallback {
                for b in sym.as_bytes() {
                    let key = format!("<0x{b:02X}>");
                    ids.push(vocab.get(&key).copied().unwrap_or(unk_id));
                }
            } else {
                ids.push(unk_id);
            }
        }
    }

    ids
}

fn split_bpe_chunks(s: &str, metaspace: bool) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for ch in s.chars() {
        if metaspace && ch == '\u{2581}' {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            current.push(ch);
        } else if ch == '\n' || ch == '\r' || ch == '\t' {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            chunks.push(ch.to_string());
        } else {
            current.push(ch);
            // Keep individual CJK chunks bounded so BPE loop stays sub-millisecond
            if current.chars().count() >= 32 {
                chunks.push(std::mem::take(&mut current));
            }
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

// ==================== UNIGRAM (SentencePiece fallback) ====================

fn encode_unigram(
    text: &str,
    pieces: &HashMap<String, (i64, f64)>,
    max_piece_len: usize,
    unk_id: i64,
    metaspace: bool,
) -> Vec<i64> {
    let normalized = if metaspace {
        let replaced = text.trim().replace(' ', "\u{2581}");
        if replaced.is_empty() {
            return Vec::new();
        }
        format!("\u{2581}{replaced}")
    } else {
        text.to_string()
    };

    let bytes = normalized.as_bytes();
    let n = bytes.len();
    let mut best_score = vec![f64::NEG_INFINITY; n + 1];
    let mut best_prev: Vec<(usize, i64)> = vec![(0, unk_id); n + 1];
    best_score[0] = 0.0;

    for i in 0..n {
        if !normalized.is_char_boundary(i) || best_score[i] == f64::NEG_INFINITY {
            continue;
        }
        let max_j = (i + max_piece_len).min(n);
        let mut matched_any = false;
        for j in (i + 1)..=max_j {
            if !normalized.is_char_boundary(j) {
                continue;
            }
            if let Some(&(id, score)) = pieces.get(&normalized[i..j]) {
                matched_any = true;
                let cand = best_score[i] + score;
                if cand > best_score[j] {
                    best_score[j] = cand;
                    best_prev[j] = (i, id);
                }
            }
        }
        if !matched_any {
            if let Some(ch) = normalized[i..].chars().next() {
                let next_i = i + ch.len_utf8();
                let cand = best_score[i] - 20.0;
                if cand > best_score[next_i] {
                    best_score[next_i] = cand;
                    best_prev[next_i] = (i, unk_id);
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut pos = n;
    while pos > 0 {
        let (prev, id) = best_prev[pos];
        out.push(id);
        if prev >= pos {
            break;
        }
        pos = prev;
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordpiece_handles_chinese_english_subwords_and_truncation() {
        let fixture = r###"{
            "added_tokens": [
                {"id": 0, "content": "[PAD]"},
                {"id": 100, "content": "[UNK]"},
                {"id": 101, "content": "[CLS]"},
                {"id": 102, "content": "[SEP]"}
            ],
            "normalizer": {
                "type": "BertNormalizer",
                "handle_chinese_chars": true,
                "lowercase": true
            },
            "post_processor": {
                "type": "TemplateProcessing",
                "single": [
                    {"SpecialToken": {"id": "[CLS]", "type_id": 0}},
                    {"Sequence": {"id": "A", "type_id": 0}},
                    {"SpecialToken": {"id": "[SEP]", "type_id": 0}}
                ],
                "special_tokens": {
                    "[CLS]": {"id": "[CLS]", "ids": [101], "tokens": ["[CLS]"]},
                    "[SEP]": {"id": "[SEP]", "ids": [102], "tokens": ["[SEP]"]}
                }
            },
            "model": {
                "type": "WordPiece",
                "unk_token": "[UNK]",
                "continuing_subword_prefix": "##",
                "vocab": {
                    "[PAD]": 0, "[UNK]": 100, "[CLS]": 101, "[SEP]": 102,
                    "重": 10, "构": 11, "rust": 12, "##er": 13, "!": 14
                }
            }
        }"###;

        let tok = HfTokenizer::from_json_str(fixture, 16).unwrap();
        let enc = tok.encode("重构 Ruster!");
        assert_eq!(enc.input_ids, vec![101, 10, 11, 12, 13, 14, 102]);
        assert_eq!(enc.attention_mask, vec![1; 7]);
        assert_eq!(enc.token_type_ids, vec![0; 7]);

        // Truncation check (max_len = 8 -> keeps 6 core tokens + CLS + SEP)
        let short_tok = HfTokenizer::from_json_str(fixture, 8).unwrap();
        let enc_long = short_tok.encode("重构重构重构重构重构");
        assert_eq!(enc_long.input_ids.len(), 8);
        assert_eq!(enc_long.input_ids[0], 101);
        assert_eq!(*enc_long.input_ids.last().unwrap(), 102);
    }

    #[test]
    fn bpe_handles_gemma2_metaspace_merges_and_byte_fallback() {
        let fixture = r#"{
            "added_tokens": [
                {"id": 1, "content": "<eos>"},
                {"id": 2, "content": "<bos>"},
                {"id": 3, "content": "<unk>"}
            ],
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "add_prefix_space": true
            },
            "post_processor": {
                "type": "TemplateProcessing",
                "single": [
                    {"SpecialToken": {"id": "<bos>", "type_id": 0}},
                    {"Sequence": {"id": "A", "type_id": 0}},
                    {"SpecialToken": {"id": "<eos>", "type_id": 0}}
                ],
                "special_tokens": {
                    "<bos>": {"id": "<bos>", "ids": [2], "tokens": ["<bos>"]},
                    "<eos>": {"id": "<eos>", "ids": [1], "tokens": ["<eos>"]}
                }
            },
            "model": {
                "type": "BPE",
                "unk_token": "<unk>",
                "byte_fallback": true,
                "vocab": {
                    "<eos>": 1, "<bos>": 2, "<unk>": 3,
                    "▁": 10, "f": 11, "i": 12, "x": 13,
                    "fi": 14, "fix": 15, "▁fix": 16,
                    "<0xE4>": 50, "<0xB8>": 51, "<0xAD>": 52
                },
                "merges": [
                    ["f", "i"],
                    ["fi", "x"],
                    ["▁", "fix"]
                ]
            }
        }"#;

        let tok = HfTokenizer::from_json_str(fixture, 32).unwrap();
        // "fix 中": "▁fix" merges to 16; "▁" is 10; "中" UTF-8 is E4 B8 AD -> byte fallback 50,51,52
        let enc = tok.encode("fix 中");
        assert_eq!(enc.input_ids, vec![2, 16, 10, 50, 51, 52, 1]);
    }
}
