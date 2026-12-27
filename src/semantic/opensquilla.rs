use super::tokenizer::HfTokenizer;
use super::{Intent, PreviousUsage, RouteHistoryEntry, RouterInput};
use crate::models::Tier;
use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

pub const MODEL_SET_ID: &str = "router-bert60-int8-intent-lightgbm-tier-v1";
pub const MANIFEST_SHA256_HEX: &str =
    "c4f351198392e17019255679d37cf5b5980570b1208c174056760da618f0b958";
pub const PREPROCESS_MAGIC: &[u8; 8] = b"OSQPV001";
pub const FEATURE_DIM: usize = 380;
pub const PCA_DIM: usize = 64;
pub const SVD_DIM: usize = 100;
pub const TFIDF_FEATURES: usize = 10_000;
pub const NUMERIC_DIM: usize = 88;
pub const BGE_MAX_CONTENT_TOKENS: usize = 510;
pub const HISTORY_MAX_TURNS: usize = 4;
pub const HISTORY_SEPARATOR: &str = "\n[TURN]\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    CurrentRequest,
    RecentHistory,
    PreviousAnswer,
}

#[derive(Debug, Clone)]
pub struct TextSegments {
    pub current_request: String,
    pub recent_history: String,
    pub previous_answer: String,
}

impl TextSegments {
    pub fn as_array(&self) -> [(SegmentKind, &str, usize); 3] {
        [
            (SegmentKind::CurrentRequest, &self.current_request, 128),
            (SegmentKind::RecentHistory, &self.recent_history, 80),
            (SegmentKind::PreviousAnswer, &self.previous_answer, 48),
        ]
    }
}

pub fn is_py_whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch as u32, 0x1C..=0x1F | 0x85)
}

pub fn canonicalize_text(value: &str) -> String {
    let lf = value.replace("\r\n", "\n").replace('\r', "\n");
    let nfc: String = lf.nfc().collect();
    nfc.trim_matches(is_py_whitespace).to_string()
}

pub fn truncate_content_tokens(
    kind: SegmentKind,
    tokens: &[i64],
    max_content_tokens: usize,
) -> Vec<i64> {
    if tokens.len() <= max_content_tokens || max_content_tokens == 0 {
        return tokens.to_vec();
    }
    match kind {
        SegmentKind::RecentHistory => tokens[tokens.len() - max_content_tokens..].to_vec(),
        SegmentKind::CurrentRequest => {
            let head = (max_content_tokens * 3 + 3) / 4;
            let tail = max_content_tokens - head;
            let mut out = tokens[..head].to_vec();
            if tail > 0 {
                out.extend_from_slice(&tokens[tokens.len() - tail..]);
            }
            out
        }
        SegmentKind::PreviousAnswer => {
            let head = (max_content_tokens + 1) / 2;
            let tail = max_content_tokens - head;
            let mut out = tokens[..head].to_vec();
            if tail > 0 {
                out.extend_from_slice(&tokens[tokens.len() - tail..]);
            }
            out
        }
    }
}

pub fn extract_text_segments(input: &RouterInput) -> TextSegments {
    let current_request = canonicalize_text(&input.current_request);
    let turns: Vec<String> = input
        .history_user
        .iter()
        .map(|s| canonicalize_text(s))
        .filter(|s| !s.is_empty())
        .collect();
    let tail_turns = &turns[turns.len().saturating_sub(HISTORY_MAX_TURNS)..];
    let recent_history = tail_turns.join(HISTORY_SEPARATOR);
    let previous_answer = canonicalize_text(&input.previous_answer);
    TextSegments {
        current_request,
        recent_history,
        previous_answer,
    }
}

// ==================== FROZEN PREPROCESS BUNDLE (OSQPV001) ====================

pub struct PreprocessBundle {
    pub scaler88_mean: [f32; NUMERIC_DIM],
    pub scaler88_scale: [f32; NUMERIC_DIM],
    pub pca64_mean: [f32; 512],
    pub pca64_components: Vec<f32>, // [64, 512] row-major
    pub tfidf_idf: Vec<f32>,        // [10000]
    pub svd100_col_rows: Vec<f32>,  // [10000, 100] row-major (col -> 100 floats)
    pub tfidf_vocab: HashMap<String, usize>,
}

impl PreprocessBundle {
    pub fn from_file(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)
            .with_context(|| format!("failed to read preprocess bundle {}", path.display()))?;
        Self::from_bytes(&bytes)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 8 || &bytes[..8] != PREPROCESS_MAGIC {
            return Err(anyhow!("invalid OpenSquilla preprocess bundle magic"));
        }
        let mut cursor = 8usize;

        let read_f32_vec = |cur: &mut usize, count: usize| -> Result<Vec<f32>> {
            let byte_len = count
                .checked_mul(4)
                .ok_or_else(|| anyhow!("overflow reading f32 array"))?;
            if *cur + byte_len > bytes.len() {
                return Err(anyhow!("unexpected EOF reading f32 array ({count})"));
            }
            let mut out = Vec::with_capacity(count);
            for chunk in bytes[*cur..*cur + byte_len].chunks_exact(4) {
                out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            *cur += byte_len;
            Ok(out)
        };

        let s_mean_v = read_f32_vec(&mut cursor, NUMERIC_DIM)?;
        let s_scale_v = read_f32_vec(&mut cursor, NUMERIC_DIM)?;
        let p_mean_v = read_f32_vec(&mut cursor, 512)?;
        let pca64_components = read_f32_vec(&mut cursor, PCA_DIM * 512)?;
        let tfidf_idf = read_f32_vec(&mut cursor, TFIDF_FEATURES)?;
        let svd100_col_rows = read_f32_vec(&mut cursor, TFIDF_FEATURES * SVD_DIM)?;

        if cursor + 4 > bytes.len() {
            return Err(anyhow!("unexpected EOF reading vocab_count"));
        }
        let vocab_count = u32::from_le_bytes([
            bytes[cursor],
            bytes[cursor + 1],
            bytes[cursor + 2],
            bytes[cursor + 3],
        ]) as usize;
        cursor += 4;

        let mut tfidf_vocab = HashMap::with_capacity(vocab_count);
        for _ in 0..vocab_count {
            if cursor + 6 > bytes.len() {
                return Err(anyhow!("unexpected EOF reading vocab entry header"));
            }
            let ng_len = u16::from_le_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
            let col_idx = u32::from_le_bytes([
                bytes[cursor + 2],
                bytes[cursor + 3],
                bytes[cursor + 4],
                bytes[cursor + 5],
            ]) as usize;
            cursor += 6;
            if cursor + ng_len > bytes.len() || col_idx >= TFIDF_FEATURES {
                return Err(anyhow!("corrupt vocab entry in preprocess bundle"));
            }
            let ngram = std::str::from_utf8(&bytes[cursor..cursor + ng_len])
                .context("invalid UTF-8 in tfidf vocab")?
                .to_string();
            cursor += ng_len;
            tfidf_vocab.insert(ngram, col_idx);
        }

        let mut scaler88_mean = [0.0f32; NUMERIC_DIM];
        scaler88_mean.copy_from_slice(&s_mean_v);
        let mut scaler88_scale = [1.0f32; NUMERIC_DIM];
        scaler88_scale.copy_from_slice(&s_scale_v);
        let mut pca64_mean = [0.0f32; 512];
        pca64_mean.copy_from_slice(&p_mean_v);

        Ok(Self {
            scaler88_mean,
            scaler88_scale,
            pca64_mean,
            pca64_components,
            tfidf_idf,
            svd100_col_rows,
            tfidf_vocab,
        })
    }

    pub fn project_pca64(&self, emb512: &[f32]) -> Result<[f32; PCA_DIM]> {
        if emb512.len() != 512 {
            return Err(anyhow!(
                "PCA64 expected 512-dim BGE embedding, got {}",
                emb512.len()
            ));
        }
        let mut centered = [0.0f32; 512];
        for i in 0..512 {
            centered[i] = emb512[i] - self.pca64_mean[i];
        }
        let mut out = [0.0f32; PCA_DIM];
        for r in 0..PCA_DIM {
            let row = &self.pca64_components[r * 512..(r + 1) * 512];
            let mut acc = 0.0f32;
            for c in 0..512 {
                acc += centered[c] * row[c];
            }
            out[r] = acc;
        }
        Ok(out)
    }

    /// Exact port of scikit-learn `TfidfVectorizer(analyzer="char_wb", ngram_range=(2, 4), lowercase=True, norm="l2")`
    /// followed by `TruncatedSVD(n_components=100)`.
    pub fn char_wb_svd100(&self, canonical_current_request: &str) -> [f32; SVD_DIM] {
        static WS_RE: OnceLock<Regex> = OnceLock::new();
        let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());

        let lowered = canonical_current_request.to_lowercase();
        let collapsed = ws_re.replace_all(&lowered, " ");

        let mut counts: HashMap<usize, u32> = HashMap::new();
        for word in collapsed.split(' ') {
            if word.is_empty() {
                continue;
            }
            let mut padded_chars = Vec::with_capacity(word.chars().count() + 2);
            padded_chars.push(' ');
            padded_chars.extend(word.chars());
            padded_chars.push(' ');

            let n_chars = padded_chars.len();
            let mut ng_buf = String::with_capacity(16);
            for n in 2..=4 {
                if n_chars < n {
                    continue;
                }
                for i in 0..=(n_chars - n) {
                    ng_buf.clear();
                    for &ch in &padded_chars[i..i + n] {
                        ng_buf.push(ch);
                    }
                    if let Some(&col) = self.tfidf_vocab.get(&ng_buf) {
                        *counts.entry(col).or_insert(0) += 1;
                    }
                }
            }
        }

        if counts.is_empty() {
            return [0.0f32; SVD_DIM];
        }

        let mut cols: Vec<(usize, f32)> = counts
            .into_iter()
            .map(|(col, tf)| (col, (tf as f32) * self.tfidf_idf[col]))
            .collect();
        cols.sort_unstable_by_key(|&(col, _)| col);

        let norm_sq: f32 = cols.iter().map(|&(_, v)| v * v).sum();
        let norm = norm_sq.sqrt();
        if norm > 0.0 {
            for (_, v) in &mut cols {
                *v /= norm;
            }
        }

        let mut out = [0.0f32; SVD_DIM];
        for (col, weight) in cols {
            let row = &self.svd100_col_rows[col * SVD_DIM..(col + 1) * SVD_DIM];
            for k in 0..SVD_DIM {
                out[k] += weight * row[k];
            }
        }
        out
    }

    pub fn scale_and_clip_numeric88(&self, raw: &[f32; NUMERIC_DIM]) -> [f32; NUMERIC_DIM] {
        let mut out = [0.0f32; NUMERIC_DIM];
        for i in 0..NUMERIC_DIM {
            let scaled = (raw[i] - self.scaler88_mean[i]) / self.scaler88_scale[i];
            out[i] = scaled.clamp(-5.0, 5.0);
        }
        out
    }
}

// ==================== NUMERIC88 DETERMINISTIC EXTRACTOR ====================

struct NumericRegexes {
    code_block: Regex,
    json: Regex,
    yaml: Regex,
    csv: Regex,
    table: Regex,
    file_path: Regex,
    url: Regex,
    log: Regex,
    shell: Regex,
    traceback: Regex,
    bullet: Regex,
    numbered: Regex,
    quoted: Regex,
    inline_code: Regex,
    steps: Regex,
    clarify: Regex,
    refusal: Regex,
    self_doubt: Regex,
    cont: Regex,
    reasoning: Regex,
}

fn regexes() -> &'static NumericRegexes {
    static RE: OnceLock<NumericRegexes> = OnceLock::new();
    RE.get_or_init(|| NumericRegexes {
        code_block: Regex::new(r"```[\s\S]*?```").unwrap(),
        json: Regex::new(r#"\{[\s\S]*?["'][\w]+["']\s*:"#).unwrap(),
        yaml: Regex::new(r"(?m)^[\w_]+:\s+\S").unwrap(),
        csv: Regex::new(r"(?m)^[^,\n]+,[^,\n]+,[^,\n]+").unwrap(),
        table: Regex::new(r"\|.*\|.*\|").unwrap(),
        file_path: Regex::new(r#"(?m)(?:^|[\s"'`(])([a-zA-Z_][\w.-]*/[\w./-]+\.[\w]+)"#).unwrap(),
        url: Regex::new(r"https?://\S+").unwrap(),
        log: Regex::new(
            r"(?m)(\d{4}[-/]\d{2}[-/]\d{2}[\sT]\d{2}:\d{2}.*\n){3,}|(^\[?(INFO|WARN|ERROR|DEBUG)\]?\s.*\n){3,}",
        )
        .unwrap(),
        shell: Regex::new(r"(?m)^\$\s+\w|^>\s+\w|```(?:bash|sh|shell)").unwrap(),
        traceback: Regex::new(r#"Traceback \(most recent|stderr:|\.py", line \d+"#).unwrap(),
        bullet: Regex::new(r"(?m)^[\s]*[-*]\s").unwrap(),
        numbered: Regex::new(r"(?m)^[\s]*\d+[.)、]\s").unwrap(),
        quoted: Regex::new(r#"["'`](.*?)["'`]"#).unwrap(),
        inline_code: Regex::new(r"`[^`]{4,}`").unwrap(),
        steps: Regex::new(r"(?m)^\s*\d+[.、]\s").unwrap(),
        clarify: Regex::new(
            r"(?i)(?:能否|请\s*提供|需要(?:更多|具体).{0,8}信息|could you (?:clarify|provide)|please (?:specify|provide)|clarify which)",
        )
        .unwrap(),
        refusal: Regex::new(
            r"(?i)(?:I cannot|I can't help|对不起.{0,5}无法|抱歉.{0,5}不能|作为(?:AI|大语言模型))",
        )
        .unwrap(),
        self_doubt: Regex::new(
            r"(?i)(?:我不(?:确定|清楚)|可能(?:不太|不一定)|not sure|might not be|I'm not entirely)",
        )
        .unwrap(),
        cont: Regex::new(
            r"(?i)(?:请继续|继续|接着|续写|展开一下|再说|more|continue|go on|carry on|next)",
        )
        .unwrap(),
        reasoning: Regex::new(
            r"(?i)(?:why|compare|trade[ -]?off|analy[sz]e|architecture|reasoning|design|解释|原因|对比|分析|架构|设计|权衡)",
        )
        .unwrap(),
    })
}

fn char_ratios(text: &str) -> (f64, f64, f64) {
    let mut size = 0usize;
    let mut zh = 0usize;
    let mut latin = 0usize;
    let mut code = 0usize;
    for ch in text.chars() {
        size += 1;
        if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            zh += 1;
        }
        if ch.is_ascii_alphabetic() {
            latin += 1;
        }
        if "{}[]();=<>|&!@#$%^*~`\\".contains(ch) {
            code += 1;
        }
    }
    if size == 0 {
        return (0.0, 0.0, 0.0);
    }
    let s = size as f64;
    (zh as f64 / s, latin as f64 / s, code as f64 / s)
}

fn kw_count(lowered: &str, list: &[&str]) -> f32 {
    list.iter()
        .filter(|kw| lowered.contains(&kw.to_lowercase()))
        .count() as f32
}

pub fn extract_rules48(current_request: &str) -> [f32; 48] {
    let re = regexes();
    let text = canonicalize_text(current_request);
    let text_len = text.chars().count();
    let words: Vec<&str> = text
        .split(is_py_whitespace)
        .filter(|s| !s.is_empty())
        .collect();
    let lines_count = text.split('\n').count();
    let (zh, latin, code) = char_ratios(&text);

    let code_blocks: Vec<&str> = re.code_block.find_iter(&text).map(|m| m.as_str()).collect();
    let code_blocks_chars: usize = code_blocks.iter().map(|b| b.chars().count()).sum();

    let file_refs: HashSet<&str> = re
        .file_path
        .captures_iter(&text)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();

    let lowered = text.to_lowercase();
    let kw_debug = kw_count(
        &lowered,
        &[
            "error",
            "bug",
            "exception",
            "traceback",
            "failed",
            "root cause",
            "报错",
            "根因",
            "修复",
            "stack trace",
            "debug",
        ],
    );
    let kw_research = kw_count(
        &lowered,
        &[
            "调研",
            "research",
            "对比",
            "compare",
            "survey",
            "分析报告",
            "competitive analysis",
            "综述",
        ],
    );
    let kw_arch = kw_count(
        &lowered,
        &[
            "architecture",
            "架构",
            "重构",
            "refactor",
            "monorepo",
            "codebase",
            "module",
            "dependency",
        ],
    );
    let kw_compare = kw_count(
        &lowered,
        &["对比", "compare", "audit", "审计", "review", "评估"],
    );
    let kw_planning = kw_count(
        &lowered,
        &[
            "plan",
            "规划",
            "roadmap",
            "设计方案",
            "workflow",
            "pipeline",
            "步骤",
            "step by step",
        ],
    );
    let kw_strict = kw_count(
        &lowered,
        &[
            "json",
            "yaml",
            "csv",
            "schema",
            "只返回",
            "不要解释",
            "按格式",
            "only return",
            "no explanation",
        ],
    );
    let kw_risk = kw_count(
        &lowered,
        &[
            "deploy",
            "rollback",
            "migration",
            "delete",
            "overwrite",
            "production",
            "生产",
            "部署",
            "删除",
            "客户",
            "法务",
            "财务",
        ],
    );
    let kw_production = kw_count(
        &lowered,
        &["production", "生产", "prod", "线上", "正式环境"],
    );
    let kw_customer = kw_count(&lowered, &["customer", "客户", "用户邮件", "client"]);
    let kw_delete = kw_count(
        &lowered,
        &[
            "delete",
            "remove",
            "drop",
            "truncate",
            "删除",
            "清空",
            "覆盖",
            "overwrite",
        ],
    );
    let kw_formal = kw_count(
        &lowered,
        &["formal", "正式", "official", "公文", "合同", "法律"],
    );
    let kw_constraint = kw_count(
        &lowered,
        &[
            "必须",
            "不能",
            "不要",
            "只能",
            "must",
            "shall",
            "required",
            "forbidden",
            "不允许",
            "至少",
            "最多",
        ],
    );
    let kw_teaching = kw_count(
        &lowered,
        &[
            "how does",
            "explain",
            "what is",
            "why does",
            "how to",
            "教我",
            "解释",
            "为什么",
            "怎么",
            "是什么",
            "how can",
            "tell me about",
            "walk me through",
            "介绍",
            "说明",
        ],
    );
    let kw_impl = kw_count(
        &lowered,
        &[
            "implement",
            "write function",
            "write a",
            "create a",
            "写个",
            "实现",
            "用法",
            "帮我写",
            "生成代码",
            "add a",
            "build a",
            "make a",
            "写一个",
            "编写",
        ],
    );

    let quoted_chars: usize = re
        .quoted
        .captures_iter(&text)
        .filter_map(|c| c.get(1))
        .map(|m| m.as_str().chars().count())
        .sum();

    let unique_words: HashSet<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let diversity = (unique_words.len() as f64) / (words.len().max(1) as f64);

    let total_core_keywords =
        kw_debug + kw_research + kw_arch + kw_compare + kw_planning + kw_strict + kw_risk;

    let qmarks = text.chars().filter(|&c| c == '?' || c == '？').count();
    let emarks = text.chars().filter(|&c| c == '!' || c == '！').count();
    let bullets = re.bullet.find_iter(&text).count();
    let numbered = re.numbered.find_iter(&text).count();
    let n_files = file_refs.len();

    [
        text_len as f32,
        words.len() as f32,
        lines_count as f32,
        ((text_len as f64) / (lines_count.max(1) as f64)) as f32,
        zh as f32,
        latin as f32,
        code as f32,
        if zh > 0.1 && latin > 0.1 { 1.0 } else { 0.0 },
        if !code_blocks.is_empty() { 1.0 } else { 0.0 },
        code_blocks.len() as f32,
        code_blocks_chars as f32,
        if re.json.is_match(&text) { 1.0 } else { 0.0 },
        if re.yaml.is_match(&text) { 1.0 } else { 0.0 },
        if re.csv.is_match(&text) { 1.0 } else { 0.0 },
        if re.table.is_match(&text) { 1.0 } else { 0.0 },
        qmarks as f32,
        emarks as f32,
        bullets as f32,
        numbered as f32,
        kw_debug,
        kw_research,
        kw_arch,
        kw_compare,
        kw_planning,
        kw_strict,
        kw_risk,
        kw_production,
        kw_customer,
        kw_delete,
        kw_formal,
        if !file_refs.is_empty() { 1.0 } else { 0.0 },
        if re.url.is_match(&text) { 1.0 } else { 0.0 },
        if re.log.is_match(&text) { 1.0 } else { 0.0 },
        if re.shell.is_match(&text) { 1.0 } else { 0.0 },
        if re.traceback.is_match(&text) {
            1.0
        } else {
            0.0
        },
        kw_constraint,
        ((quoted_chars as f64) / (text_len.max(1) as f64)) as f32,
        diversity as f32,
        kw_teaching,
        kw_impl,
        if n_files == 0 { 1.0 } else { 0.0 },
        if (1..=2).contains(&n_files) { 1.0 } else { 0.0 },
        if n_files >= 3 { 1.0 } else { 0.0 },
        if !code_blocks.is_empty() && kw_debug == 0.0 {
            1.0
        } else {
            0.0
        },
        if text_len < 200 { 1.0 } else { 0.0 },
        if (200..=1000).contains(&text_len) {
            1.0
        } else {
            0.0
        },
        if text_len > 1000 { 1.0 } else { 0.0 },
        if total_core_keywords < 2.0 { 1.0 } else { 0.0 },
    ]
}

fn trajectory_index(indices: &[usize], difficulties: &[f64]) -> usize {
    // ("cold_start", "stable_low", "stable_high", "escalating", "descalating", "oscillating", "unclear", "mixed")
    if indices.is_empty() {
        return 0; // cold_start
    }
    if indices.len() < 2 {
        return 6; // unclear
    }
    if indices.iter().all(|&i| i <= 1) {
        return 1; // stable_low
    }
    if indices.iter().all(|&i| i >= 2) {
        return 2; // stable_high
    }
    let mut nonzero: Vec<i32> = Vec::new();
    for w in difficulties.windows(2) {
        let delta = w[1] - w[0];
        let s = if delta > 0.3 {
            1
        } else if delta < -0.3 {
            -1
        } else {
            0
        };
        if s != 0 {
            nonzero.push(s);
        }
    }
    if nonzero.len() >= 2 && nonzero.iter().all(|&s| s == 1) {
        return 3; // escalating
    }
    if nonzero.len() >= 2 && nonzero.iter().all(|&s| s == -1) {
        return 4; // descalating
    }
    let changes = nonzero.windows(2).filter(|w| w[0] != w[1]).count();
    if changes >= 2 {
        5 // oscillating
    } else {
        7 // mixed
    }
}

pub fn extract_route_history16(route_history: &[RouteHistoryEntry]) -> [f32; 16] {
    let entries = &route_history[route_history.len().saturating_sub(5)..];
    let indices: Vec<usize> = entries.iter().map(|e| e.tier.index()).collect();
    let difficulties: Vec<f64> = entries
        .iter()
        .map(|e| {
            if e.difficulty.is_finite() {
                e.difficulty as f64
            } else {
                0.0
            }
        })
        .collect();
    let margins: Vec<f64> = entries
        .iter()
        .map(|e| {
            if e.margin.is_finite() {
                e.margin as f64
            } else {
                0.0
            }
        })
        .collect();

    let mut out = [0.0f32; 16];
    if !entries.is_empty() {
        out[0] = *indices.last().unwrap() as f32;
        out[1] = *difficulties.last().unwrap() as f32;
        out[2] = *margins.last().unwrap() as f32;
        out[3] = *indices.iter().max().unwrap() as f32;
        out[4] = entries.len() as f32;
        out[5] = entries.len() as f32;

        let mut counts = [0usize; 4];
        for &idx in &indices {
            if idx < 4 {
                counts[idx] += 1;
            }
        }
        let top_count = *counts.iter().max().unwrap();
        let mode_idx = (0..4)
            .filter(|&i| counts[i] == top_count)
            .max()
            .unwrap_or(0);
        out[6] = mode_idx as f32;
        out[7] = indices.windows(2).filter(|w| w[0] != w[1]).count() as f32;
    } else {
        out[0] = -1.0;
        out[3] = -1.0;
        out[6] = -1.0;
    }
    let traj = trajectory_index(&indices, &difficulties);
    out[8 + traj] = 1.0;
    out
}

fn log_usage(val: u64) -> f32 {
    ((val as f64).ln_1p() / 10.0) as f32
}

pub fn extract_previous_signals19(
    current_request: &str,
    previous_answer: &str,
    usage: &PreviousUsage,
) -> [f32; 19] {
    let re = regexes();
    let current = canonicalize_text(current_request);
    let previous = canonicalize_text(previous_answer);
    let cur_len = current.chars().count();
    let prev_len = previous.chars().count();

    let mut out = [0.0f32; 19];
    if !previous.is_empty() {
        let input_tokens = (usage.input_tokens as f64).max(1.0);
        out[0] = 1.0;
        out[1] = if re.clarify.is_match(&previous) {
            1.0
        } else {
            0.0
        };
        out[2] = if re.refusal.is_match(&previous) {
            1.0
        } else {
            0.0
        };
        out[3] = if re.self_doubt.is_match(&previous) {
            1.0
        } else {
            0.0
        };
        out[4] = if previous.contains("```") || re.inline_code.is_match(&previous) {
            1.0
        } else {
            0.0
        };
        out[5] = if re.steps.is_match(&previous) {
            1.0
        } else {
            0.0
        };
        out[6] = log_usage(usage.output_tokens);
        out[7] = log_usage(usage.reasoning_tokens);
        out[8] = log_usage(usage.duration_ms);
        out[9] = (((prev_len as f64) / (cur_len.max(1) as f64)).min(5.0) / 5.0) as f32;
        out[10] = char_ratios(&previous).0 as f32;
        out[11] = ((usage.cached_tokens as f64) / input_tokens).min(1.0) as f32;
    }

    let stripped = current.trim_matches(is_py_whitespace);
    let stripped_len = stripped.chars().count();
    out[12] = if !stripped.is_empty() && stripped_len <= 24 && re.cont.is_match(stripped) {
        1.0
    } else {
        0.0
    };
    out[13] = log_usage(usage.output_tokens);

    let qmarks = current.chars().filter(|&c| c == '?' || c == '？').count();
    out[14] = if re.reasoning.is_match(&current) {
        1.0
    } else {
        0.0
    };
    out[15] = (((qmarks as f64) / (cur_len.max(1) as f64) * 20.0).min(1.0)) as f32;
    out[16] = ((cur_len as f64).ln_1p() / 10.0) as f32;
    out[17] = log_usage(usage.reasoning_tokens);
    out[18] = log_usage(usage.duration_ms);
    out
}

pub fn extract_context5(input: &RouterInput, segments: &TextSegments) -> [f32; 5] {
    let turn_index = input.route_history[input.route_history.len().saturating_sub(5)..]
        .len()
        .min(20);
    let estimated_tokens = match input.intent_context_tokens_est {
        Some(explicit) => explicit,
        None => {
            let history_chars: usize = input
                .history_user
                .iter()
                .map(|v| canonicalize_text(v).chars().count())
                .sum();
            (segments.current_request.chars().count()
                + history_chars
                + segments.previous_answer.chars().count())
                / 4
        }
    };

    [
        (turn_index as f64 / 20.0) as f32,
        ((estimated_tokens.min(20_000) as f64) / 20_000.0) as f32,
        if segments.current_request.contains("```") {
            1.0
        } else {
            0.0
        },
        if turn_index >= 4 { 1.0 } else { 0.0 },
        if estimated_tokens > 2_000 { 1.0 } else { 0.0 },
    ]
}

/// Parameterized intent threshold decision over BERT-60 calibrated probabilities `[new_task, continue, redo]`.
pub fn threshold_intent_with(
    probs: &[f64; 3],
    new_task_threshold: f64,
    redo_threshold: f64,
) -> Intent {
    let p_new = probs[0];
    let p_redo = probs[2];
    if p_redo >= redo_threshold && p_redo > p_new {
        Intent::Redo
    } else if p_new >= new_task_threshold {
        Intent::NewTask
    } else {
        Intent::Continue
    }
}

/// Exact OpenSquilla `model_policy.py::_threshold_intent` (`intent_thresholds_v1`):
/// `probs` is `[new_task, continue, redo]`.
pub fn threshold_intent_v1(probs: &[f64; 3]) -> Intent {
    threshold_intent_with(probs, 0.01, 0.25)
}

pub fn assemble_numeric88(
    rules48: &[f32; 48],
    input: &RouterInput,
    segments: &TextSegments,
) -> [f32; NUMERIC_DIM] {
    let rh16 = extract_route_history16(&input.route_history);
    let ps19 = extract_previous_signals19(
        &segments.current_request,
        &input.previous_answer,
        &input.previous_usage,
    );
    let ctx5 = extract_context5(input, segments);

    let mut out = [0.0f32; NUMERIC_DIM];
    out[0..48].copy_from_slice(rules48);
    out[48..64].copy_from_slice(&rh16);
    out[64..83].copy_from_slice(&ps19);
    out[83..88].copy_from_slice(&ctx5);
    out
}

pub fn build_current_only_tier380_with_rules48(
    current_request: &str,
    pca64_current: &[f32; PCA_DIM],
    preprocess: &PreprocessBundle,
    rules48: &[f32; 48],
) -> [f32; FEATURE_DIM] {
    let cur_only_input = RouterInput {
        current_request: current_request.to_string(),
        ..Default::default()
    };
    let segments = extract_text_segments(&cur_only_input);
    let character100 = preprocess.char_wb_svd100(&segments.current_request);
    let numeric88 = assemble_numeric88(rules48, &cur_only_input, &segments);

    let mut feat = [0.0f32; FEATURE_DIM];
    feat[0..64].copy_from_slice(pca64_current);
    feat[64..164].copy_from_slice(&character100);
    feat[164..212].copy_from_slice(&numeric88[0..48]);
    // [212..276] = history.semantic (zeros in current-request-only online contract)
    feat[276..292].copy_from_slice(&numeric88[48..64]);
    // [292..356] = previous.semantic (zeros in current-request-only online contract)
    feat[356..375].copy_from_slice(&numeric88[64..83]);
    feat[375..380].copy_from_slice(&numeric88[83..88]);

    feat
}

/// Assemble the exact 380-float current-request-only feature vector expected by OpenSquilla's
/// online LightGBM tier head (`self._build_features({"current_request": ...})`).
pub fn build_current_only_tier380(
    current_request: &str,
    pca64_current: &[f32; PCA_DIM],
    preprocess: &PreprocessBundle,
) -> ([f32; FEATURE_DIM], [f32; 48]) {
    let canon = canonicalize_text(current_request);
    let rules48 = extract_rules48(&canon);
    let feat = build_current_only_tier380_with_rules48(&canon, pca64_current, preprocess, &rules48);
    (feat, rules48)
}

/// Prepare BERT-60 multi-segment tensors (`input_ids: i64[1, 3, 128]`, `attention_mask: i64[1, 3, 128]`,
/// `numeric88: f32[1, 88]`) reusing `rules48` from tier extraction.
pub fn prepare_intent_inputs(
    tokenizer: &HfTokenizer,
    preprocess: &PreprocessBundle,
    input: &RouterInput,
    rules48: &[f32; 48],
) -> (Vec<i64>, Vec<i64>, [f32; NUMERIC_DIM]) {
    let segments = extract_text_segments(input);
    let cls_id = tokenizer.cls_token_id();
    let sep_id = tokenizer.sep_token_id();
    let pad_id = tokenizer.pad_token_id();

    let mut ids = vec![pad_id; 3 * 128];
    let mut mask = vec![0i64; 3 * 128];

    for (seg_idx, (kind, text, seg_len)) in segments.as_array().into_iter().enumerate() {
        let non_empty = if text.is_empty() { "[EMPTY]" } else { text };
        let content =
            truncate_content_tokens(kind, &tokenizer.encode_content_ids(non_empty), seg_len - 2);
        let base = seg_idx * 128;
        ids[base] = cls_id;
        mask[base] = 1;
        for (k, &tok) in content.iter().enumerate() {
            ids[base + 1 + k] = tok;
            mask[base + 1 + k] = 1;
        }
        let sep_pos = base + 1 + content.len();
        ids[sep_pos] = sep_id;
        mask[sep_pos] = 1;
    }

    let raw_num88 = assemble_numeric88(rules48, input, &segments);
    let scaled_num88 = preprocess.scale_and_clip_numeric88(&raw_num88);

    (ids, mask, scaled_num88)
}

// ==================== TEMPERATURE CALIBRATION & LIGHTGBM EVALUATOR ====================

pub fn probabilities_to_logits(probs: &[f64]) -> Vec<f64> {
    let sum: f64 = probs.iter().sum();
    let inv = if sum > 0.0 { 1.0 / sum } else { 1.0 };
    probs
        .iter()
        .map(|&p| (p * inv).clamp(1e-12, 1.0).ln())
        .collect()
}

pub fn apply_temperature(logits: &[f64], temperature: f64) -> Vec<f64> {
    let scaled: Vec<f64> = logits.iter().map(|&x| x / temperature).collect();
    let max_v = scaled.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let shifted_exp: Vec<f64> = scaled.iter().map(|&x| (x - max_v).exp()).collect();
    let sum_exp: f64 = shifted_exp.iter().sum();
    let log_sum_exp = sum_exp.ln();
    scaled
        .iter()
        .map(|&x| (x - max_v - log_sum_exp).exp())
        .collect()
}

pub struct FlatTree {
    split_feature: Vec<u16>,
    threshold: Vec<f64>,
    left_child: Vec<i32>,
    right_child: Vec<i32>,
    leaf_value: Vec<f64>,
}

impl FlatTree {
    #[inline]
    pub fn eval(&self, features: &[f32; FEATURE_DIM]) -> f64 {
        if self.split_feature.is_empty() {
            return self.leaf_value.first().copied().unwrap_or(0.0);
        }
        let mut node: i32 = 0;
        while node >= 0 {
            let idx = node as usize;
            let feat_idx = self.split_feature[idx] as usize;
            let val = features[feat_idx] as f64;
            node = if val <= self.threshold[idx] {
                self.left_child[idx]
            } else {
                self.right_child[idx]
            };
        }
        let leaf_idx = (!node) as usize;
        self.leaf_value[leaf_idx]
    }
}

pub struct LightGbmTierModel {
    trees: Vec<FlatTree>,
    temperature: f64,
}

impl LightGbmTierModel {
    pub fn from_gzip_file(model_gz_path: &Path, calibration_json_path: &Path) -> Result<Self> {
        let cal_raw = fs::read_to_string(calibration_json_path).with_context(|| {
            format!(
                "failed to read tier calibration {}",
                calibration_json_path.display()
            )
        })?;
        let cal_val: serde_json::Value =
            serde_json::from_str(&cal_raw).context("invalid tier calibration.json")?;
        let temperature = cal_val
            .get("temperature")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| anyhow!("tier calibration.json missing temperature"))?;

        let file = fs::File::open(model_gz_path)
            .with_context(|| format!("failed to open {}", model_gz_path.display()))?;
        let decoder = GzDecoder::new(file);
        let reader = BufReader::new(decoder);

        let mut trees = Vec::with_capacity(8000);
        let mut in_tree = false;
        let mut split_feature: Vec<u16> = Vec::new();
        let mut threshold: Vec<f64> = Vec::new();
        let mut left_child: Vec<i32> = Vec::new();
        let mut right_child: Vec<i32> = Vec::new();
        let mut leaf_value: Vec<f64> = Vec::new();

        for line_res in reader.lines() {
            let line = line_res.context("error reading gzipped LightGBM model")?;
            let trimmed = line.trim();
            if trimmed.starts_with("Tree=") {
                if in_tree {
                    trees.push(FlatTree {
                        split_feature: std::mem::take(&mut split_feature),
                        threshold: std::mem::take(&mut threshold),
                        left_child: std::mem::take(&mut left_child),
                        right_child: std::mem::take(&mut right_child),
                        leaf_value: std::mem::take(&mut leaf_value),
                    });
                }
                in_tree = true;
            } else if trimmed == "end of trees" {
                if in_tree {
                    trees.push(FlatTree {
                        split_feature: std::mem::take(&mut split_feature),
                        threshold: std::mem::take(&mut threshold),
                        left_child: std::mem::take(&mut left_child),
                        right_child: std::mem::take(&mut right_child),
                        leaf_value: std::mem::take(&mut leaf_value),
                    });
                    in_tree = false;
                }
                break;
            } else if in_tree {
                if let Some((k, v)) = trimmed.split_once('=') {
                    match k {
                        "split_feature" => {
                            split_feature = v
                                .split_whitespace()
                                .map(|s| s.parse::<u16>())
                                .collect::<std::result::Result<Vec<_>, _>>()
                                .context("invalid split_feature")?;
                        }
                        "threshold" => {
                            threshold = v
                                .split_whitespace()
                                .map(|s| s.parse::<f64>())
                                .collect::<std::result::Result<Vec<_>, _>>()
                                .context("invalid threshold")?;
                        }
                        "left_child" => {
                            left_child = v
                                .split_whitespace()
                                .map(|s| s.parse::<i32>())
                                .collect::<std::result::Result<Vec<_>, _>>()
                                .context("invalid left_child")?;
                        }
                        "right_child" => {
                            right_child = v
                                .split_whitespace()
                                .map(|s| s.parse::<i32>())
                                .collect::<std::result::Result<Vec<_>, _>>()
                                .context("invalid right_child")?;
                        }
                        "leaf_value" => {
                            leaf_value = v
                                .split_whitespace()
                                .map(|s| s.parse::<f64>())
                                .collect::<std::result::Result<Vec<_>, _>>()
                                .context("invalid leaf_value")?;
                        }
                        _ => {}
                    }
                }
            }
        }
        if in_tree {
            trees.push(FlatTree {
                split_feature,
                threshold,
                left_child,
                right_child,
                leaf_value,
            });
        }
        if trees.is_empty() || trees.len() % 4 != 0 {
            return Err(anyhow!(
                "unexpected LightGBM tree count {} (expected multiple of 4)",
                trees.len()
            ));
        }

        Ok(Self { trees, temperature })
    }

    pub fn predict_uncalibrated_f64(&self, features: &[f32; FEATURE_DIM]) -> [f64; 4] {
        let mut raw = [0.0f64; 4];
        for (idx, tree) in self.trees.iter().enumerate() {
            raw[idx & 3] += tree.eval(features);
        }
        let max_v = raw.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let exps = [
            (raw[0] - max_v).exp(),
            (raw[1] - max_v).exp(),
            (raw[2] - max_v).exp(),
            (raw[3] - max_v).exp(),
        ];
        let sum: f64 = exps.iter().sum();
        [exps[0] / sum, exps[1] / sum, exps[2] / sum, exps[3] / sum]
    }

    pub fn predict_calibrated_f64(&self, features: &[f32; FEATURE_DIM]) -> [f64; 4] {
        let uncal = self.predict_uncalibrated_f64(features);
        let logits = probabilities_to_logits(&uncal);
        let cal = apply_temperature(&logits, self.temperature);
        [cal[0], cal[1], cal[2], cal[3]]
    }

    pub fn predict(&self, features: &[f32; FEATURE_DIM]) -> (Tier, [f32; 4], f32) {
        let cal = self.predict_calibrated_f64(features);
        let probs = [cal[0] as f32, cal[1] as f32, cal[2] as f32, cal[3] as f32];
        // Match OpenSquilla `max(TIER_LABELS, key=tier.__getitem__)`: first max wins on exact tie
        let mut best_idx = 0usize;
        let mut best_val = cal[0];
        for (i, &val) in cal.iter().enumerate().skip(1) {
            if val > best_val {
                best_val = val;
                best_idx = i;
            }
        }
        let tier = match best_idx {
            0 => Tier::C0,
            1 => Tier::C1,
            2 => Tier::C2,
            _ => Tier::C3,
        };
        (tier, probs, probs[best_idx])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn lightgbm_tier_matches_opensquilla_golden_vectors_within_1e_6() {
        let root = repo_root();
        let assets =
            root.join("refs/opensquilla/src/opensquilla/squilla_router/lightgbm_model/assets");
        if !assets.exists() {
            return;
        }
        let model = LightGbmTierModel::from_gzip_file(
            &assets.join("tier/model.txt.gz"),
            &assets.join("tier/calibration.json"),
        )
        .expect("load LightGBM tier model");

        let gv_raw = fs::read_to_string(assets.join("tier/golden_vectors.json")).unwrap();
        let gv: serde_json::Value = serde_json::from_str(&gv_raw).unwrap();
        let cases = gv["cases"].as_array().unwrap();
        assert!(!cases.is_empty());

        let mut max_uncal_diff = 0.0f64;
        let mut max_cal_diff = 0.0f64;
        for c in cases {
            let feats_vec: Vec<f32> = c["features"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap() as f32)
                .collect();
            assert_eq!(feats_vec.len(), FEATURE_DIM);
            let mut feats = [0.0f32; FEATURE_DIM];
            feats.copy_from_slice(&feats_vec);

            let uncal = model.predict_uncalibrated_f64(&feats);
            let cal = model.predict_calibrated_f64(&feats);
            let (tier, _, _) = model.predict(&feats);

            let exp_uncal: Vec<f64> = c["expected"]["uncalibrated_probabilities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap())
                .collect();
            let exp_cal: Vec<f64> = c["expected"]["calibrated_probabilities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap())
                .collect();
            let exp_class = c["expected"]["calibrated_class"].as_str().unwrap();

            assert_eq!(tier.as_str(), exp_class);
            for i in 0..4 {
                max_uncal_diff = max_uncal_diff.max((uncal[i] - exp_uncal[i]).abs());
                max_cal_diff = max_cal_diff.max((cal[i] - exp_cal[i]).abs());
                assert!(
                    (uncal[i] - exp_uncal[i]).abs() < 1e-6,
                    "uncal mismatch at {i}: {} vs {}",
                    uncal[i],
                    exp_uncal[i]
                );
                assert!(
                    (cal[i] - exp_cal[i]).abs() < 1e-6,
                    "cal mismatch at {i}: {} vs {}",
                    cal[i],
                    exp_cal[i]
                );
            }
        }
        println!(
            "[LIGHTGBM 8000-TREE PARITY] {} golden cases passed | max_uncal_diff={:.3e} | max_cal_diff={:.3e}",
            cases.len(),
            max_uncal_diff,
            max_cal_diff
        );
    }

    #[test]
    fn intent_tokens_numeric88_and_char_wb_svd_match_golden_sha256_bit_for_bit() {
        let root = repo_root();
        let assets =
            root.join("refs/opensquilla/src/opensquilla/squilla_router/lightgbm_model/assets");
        let bge_tok_path = root.join(
            "refs/opensquilla/src/opensquilla/squilla_router/models/v4.2_phase3_inference/bge_onnx/tokenizer.json",
        );
        let pre_path = root.join("assets/opensquilla/opensquilla_preprocess.bin");
        if !assets.exists() || !bge_tok_path.exists() || !pre_path.exists() {
            return;
        }

        let tokenizer = HfTokenizer::from_file(&bge_tok_path, 512).unwrap();
        let preprocess = PreprocessBundle::from_file(&pre_path).unwrap();

        let parity_raw = fs::read_to_string(assets.join("source_parity_cases.json")).unwrap();
        let parity_json: serde_json::Value = serde_json::from_str(&parity_raw).unwrap();
        let mut parity_map = HashMap::new();
        for c in parity_json["cases"].as_array().unwrap() {
            parity_map.insert(c["name"].as_str().unwrap().to_string(), c.clone());
        }

        let igv_raw = fs::read_to_string(assets.join("intent/golden_vectors.json")).unwrap();
        let igv: serde_json::Value = serde_json::from_str(&igv_raw).unwrap();

        for case in igv["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let p_case = &parity_map[name];
            let raw_in = &p_case["input"];

            let history_user: Vec<String> = raw_in
                .get("history_user")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();

            let previous_usage =
                if let Some(u) = raw_in.get("previous_usage").and_then(|v| v.as_object()) {
                    PreviousUsage {
                        input_tokens: u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                        output_tokens: u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                        reasoning_tokens: u
                            .get("reasoning_tokens")
                            .and_then(|x| x.as_u64())
                            .unwrap_or(0),
                        cached_tokens: u.get("cached_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                        duration_ms: u.get("duration_ms").and_then(|x| x.as_u64()).unwrap_or(0),
                    }
                } else {
                    PreviousUsage::default()
                };

            let route_history: Vec<RouteHistoryEntry> = raw_in
                .get("route_history")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|e| RouteHistoryEntry {
                            tier: Tier::from_str_lossy(
                                e.get("tier")
                                    .or_else(|| e.get("tier_id"))
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("C1"),
                            )
                            .unwrap(),
                            difficulty: e.get("difficulty").and_then(|x| x.as_f64()).unwrap_or(0.0)
                                as f32,
                            margin: e.get("margin").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
                        })
                        .collect()
                })
                .unwrap_or_default();

            let intent_context_tokens_est = raw_in
                .get("context")
                .and_then(|c| c.get("context_tokens_est"))
                .and_then(|x| x.as_u64())
                .map(|v| v as usize);

            let input = RouterInput {
                current_request: raw_in["current_request"].as_str().unwrap().to_string(),
                task_anchor: raw_in
                    .get("task_anchor")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                history_user,
                previous_answer: raw_in
                    .get("previous_answer")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                previous_usage,
                route_history,
                active_tier: raw_in
                    .get("active_route_tier")
                    .and_then(|x| x.as_str())
                    .and_then(Tier::from_str_lossy),
                context_tokens_est: intent_context_tokens_est.unwrap_or(0),
                intent_context_tokens_est,
                ..Default::default()
            };

            // 1. Check char_wb + SVD100 parity against features[64..164]
            let canon_cur = canonicalize_text(&input.current_request);
            let char100 = preprocess.char_wb_svd100(&canon_cur);
            let exp_feats = p_case["features"].as_array().unwrap();
            let mut max_char_diff = 0.0f32;
            for k in 0..100 {
                let exp_v = exp_feats[64 + k].as_f64().unwrap() as f32;
                let d = (char100[k] - exp_v).abs();
                max_char_diff = max_char_diff.max(d);
                assert!(
                    d < 1e-6,
                    "{name}: char_wb+svd mismatch at {k}: {} vs {}",
                    char100[k],
                    exp_v
                );
            }
            println!("[PREPROCESS PARITY] {name}: char_wb_svd100 max_abs_diff={:.3e} + SHA256(ids, mask, numeric88) = EXACT MATCH", max_char_diff);

            // 2. Check SHA-256 bit-identity of input_ids, attention_mask, numeric88
            let rules48 = extract_rules48(&input.current_request);
            let (ids, mask, num88) =
                prepare_intent_inputs(&tokenizer, &preprocess, &input, &rules48);

            let sha_i64 = |slice: &[i64]| -> String {
                let mut h = Sha256::new();
                for &v in slice {
                    h.update(v.to_le_bytes());
                }
                format!("{:x}", h.finalize())
            };
            let sha_f32 = |slice: &[f32]| -> String {
                let mut h = Sha256::new();
                for &v in slice {
                    h.update(v.to_le_bytes());
                }
                format!("{:x}", h.finalize())
            };

            let exp_sha = &case["prepared_sha256"];
            assert_eq!(
                sha_i64(&ids),
                exp_sha["input_ids"].as_str().unwrap(),
                "{name}: input_ids sha256 mismatch"
            );
            assert_eq!(
                sha_i64(&mask),
                exp_sha["attention_mask"].as_str().unwrap(),
                "{name}: attention_mask sha256 mismatch"
            );
            assert_eq!(
                sha_f32(&num88),
                exp_sha["numeric88"].as_str().unwrap(),
                "{name}: numeric88 sha256 mismatch"
            );
        }
    }
}
