use super::fastpath::HeuristicComplexityClassifier;
use super::model_manager::{ModelManager, ModelsOverview};
use super::opensquilla::{
    apply_temperature, build_current_only_tier380, build_current_only_tier380_with_rules48,
    canonicalize_text, extract_rules48, prepare_intent_inputs, threshold_intent_v1,
    threshold_intent_with, LightGbmTierModel, PreprocessBundle, SegmentKind,
    BGE_MAX_CONTENT_TOKENS, NUMERIC_DIM,
};
use super::tokenizer::HfTokenizer;
use super::{ClassifierOutput, Intent, RouteEngine, RouteFlags, RouterInput, SemanticClassifier};
use crate::models::{
    RoutingConfig, Tier, DEFAULT_INTENT_NEW_TASK_THRESHOLD, DEFAULT_INTENT_REDO_THRESHOLD,
};
use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString};
use std::fs;
use std::path::Path;
use std::ptr;
use std::sync::{Mutex, OnceLock, RwLock};

// Minimum ORT C API version requested (v17 = ORT 1.17+, compatible with 1.17..1.25+)
const ORT_MIN_API_VERSION: u32 = 17;
const BGE_MEMORY_CACHE_MAX_ENTRIES: usize = 2048;

struct OrtGlobal {
    _lib: libloading::Library,
    api: &'static ort_sys::OrtApi,
    env: *mut ort_sys::OrtEnv,
    mem_info: *mut ort_sys::OrtMemoryInfo,
}

unsafe impl Send for OrtGlobal {}
unsafe impl Sync for OrtGlobal {}

static ORT_GLOBAL: OnceLock<std::result::Result<OrtGlobal, String>> = OnceLock::new();

unsafe fn check_ort_status(
    api: &ort_sys::OrtApi,
    status: ort_sys::OrtStatusPtr,
) -> std::result::Result<(), String> {
    if status.0.is_null() {
        return Ok(());
    }
    let msg_ptr = (api.GetErrorMessage)(status.0);
    let msg = if msg_ptr.is_null() {
        "unknown ORT error".to_string()
    } else {
        CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
    };
    (api.ReleaseStatus)(status.0);
    Err(msg)
}

fn get_ort_global(dylib_path: &Path) -> Result<&'static OrtGlobal> {
    let res = ORT_GLOBAL.get_or_init(|| unsafe {
        let lib = libloading::Library::new(dylib_path)
            .map_err(|e| format!("failed to load {}: {e}", dylib_path.display()))?;
        let get_base: libloading::Symbol<
            unsafe extern "system" fn() -> *const ort_sys::OrtApiBase,
        > = lib
            .get(b"OrtGetApiBase")
            .map_err(|e| format!("missing OrtGetApiBase in {}: {e}", dylib_path.display()))?;
        let base = get_base();
        if base.is_null() {
            return Err("OrtGetApiBase returned null".into());
        }
        let ver_cstr = CStr::from_ptr(((*base).GetVersionString)()).to_string_lossy();
        let api_ptr = ((*base).GetApi)(ORT_MIN_API_VERSION);
        if api_ptr.is_null() {
            return Err(format!(
                "ONNX Runtime {ver_cstr} does not support C API v{ORT_MIN_API_VERSION}"
            ));
        }
        let api: &'static ort_sys::OrtApi = &*api_ptr;

        let log_id = CString::new("rhythm-router").unwrap();
        let mut env: *mut ort_sys::OrtEnv = ptr::null_mut();
        check_ort_status(
            api,
            (api.CreateEnv)(
                ort_sys::OrtLoggingLevel::ORT_LOGGING_LEVEL_WARNING,
                log_id.as_ptr(),
                &mut env,
            ),
        )?;
        let _ = check_ort_status(api, (api.DisableTelemetryEvents)(env));

        let mut mem_info: *mut ort_sys::OrtMemoryInfo = ptr::null_mut();
        if let Err(e) = check_ort_status(
            api,
            (api.CreateCpuMemoryInfo)(
                ort_sys::OrtAllocatorType::OrtDeviceAllocator,
                ort_sys::OrtMemType::OrtMemTypeDefault,
                &mut mem_info,
            ),
        ) {
            (api.ReleaseEnv)(env);
            return Err(e);
        }

        tracing::info!("Initialized ONNX Runtime dynamic library v{ver_cstr}");
        Ok(OrtGlobal {
            _lib: lib,
            api,
            env,
            mem_info,
        })
    });

    match res {
        Ok(g) => Ok(g),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

struct ScopedOrtValue {
    api: &'static ort_sys::OrtApi,
    ptr: *mut ort_sys::OrtValue,
}

impl Drop for ScopedOrtValue {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.ReleaseValue)(self.ptr) };
        }
    }
}

enum OrtTensorSlice<'a> {
    I64 { shape: &'a [i64], data: &'a [i64] },
    F32 { shape: &'a [i64], data: &'a [f32] },
}

struct OrtSession {
    api: &'static ort_sys::OrtApi,
    mem_info: *const ort_sys::OrtMemoryInfo,
    ptr: *mut ort_sys::OrtSession,
    input_names: Vec<String>,
    output0_name: CString,
}

unsafe impl Send for OrtSession {}

impl Drop for OrtSession {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.ReleaseSession)(self.ptr) };
        }
    }
}

impl OrtSession {
    fn load(global: &'static OrtGlobal, model_path: &Path) -> Result<Self> {
        let api = global.api;
        unsafe {
            let mut opts: *mut ort_sys::OrtSessionOptions = ptr::null_mut();
            check_ort_status(api, (api.CreateSessionOptions)(&mut opts))
                .map_err(|e| anyhow!("CreateSessionOptions failed: {e}"))?;

            let setup_res = (|| -> std::result::Result<*mut ort_sys::OrtSession, String> {
                check_ort_status(
                    api,
                    (api.SetSessionGraphOptimizationLevel)(
                        opts,
                        ort_sys::GraphOptimizationLevel::ORT_ENABLE_ALL,
                    ),
                )?;
                check_ort_status(
                    api,
                    (api.SetSessionExecutionMode)(opts, ort_sys::ExecutionMode::ORT_SEQUENTIAL),
                )?;
                check_ort_status(api, (api.SetIntraOpNumThreads)(opts, 1))?;
                check_ort_status(api, (api.SetInterOpNumThreads)(opts, 1))?;

                let k_quant = CString::new("session.x64quantprecision").unwrap();
                let v_one = CString::new("1").unwrap();
                check_ort_status(
                    api,
                    (api.AddSessionConfigEntry)(opts, k_quant.as_ptr(), v_one.as_ptr()),
                )?;

                #[cfg(target_arch = "aarch64")]
                {
                    let k_opt = CString::new("optimization.disable_specified_optimizers").unwrap();
                    let v_opt = CString::new("MatMulIntegerToFloatFusion;GeluFusionL2").unwrap();
                    check_ort_status(
                        api,
                        (api.AddSessionConfigEntry)(opts, k_opt.as_ptr(), v_opt.as_ptr()),
                    )?;
                }

                let mut session: *mut ort_sys::OrtSession = ptr::null_mut();
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::ffi::OsStrExt;
                    let wide: Vec<u16> = model_path
                        .as_os_str()
                        .encode_wide()
                        .chain(std::iter::once(0))
                        .collect();
                    check_ort_status(
                        api,
                        (api.CreateSession)(global.env, wide.as_ptr(), opts, &mut session),
                    )?;
                }
                #[cfg(not(target_os = "windows"))]
                {
                    let c_path = CString::new(model_path.to_string_lossy().as_bytes())
                        .map_err(|e| e.to_string())?;
                    check_ort_status(
                        api,
                        (api.CreateSession)(global.env, c_path.as_ptr(), opts, &mut session),
                    )?;
                }
                Ok(session)
            })();

            (api.ReleaseSessionOptions)(opts);
            let session = setup_res.map_err(|e| {
                anyhow!(
                    "failed to create ORT session for {}: {e}",
                    model_path.display()
                )
            })?;

            let mut alloc: *mut ort_sys::OrtAllocator = ptr::null_mut();
            check_ort_status(api, (api.GetAllocatorWithDefaultOptions)(&mut alloc))
                .map_err(|e| anyhow!("GetAllocatorWithDefaultOptions: {e}"))?;

            let mut in_count = 0usize;
            check_ort_status(api, (api.SessionGetInputCount)(session, &mut in_count))
                .map_err(|e| anyhow!("SessionGetInputCount: {e}"))?;
            let mut input_names = Vec::with_capacity(in_count);
            for i in 0..in_count {
                let mut name_ptr: *mut core::ffi::c_char = ptr::null_mut();
                check_ort_status(
                    api,
                    (api.SessionGetInputName)(session, i, alloc, &mut name_ptr),
                )
                .map_err(|e| anyhow!("SessionGetInputName({i}): {e}"))?;
                let s = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
                let _ = (api.AllocatorFree)(alloc, name_ptr.cast());
                input_names.push(s);
            }

            let mut out_name_ptr: *mut core::ffi::c_char = ptr::null_mut();
            check_ort_status(
                api,
                (api.SessionGetOutputName)(session, 0, alloc, &mut out_name_ptr),
            )
            .map_err(|e| anyhow!("SessionGetOutputName(0): {e}"))?;
            let out_name_str = CStr::from_ptr(out_name_ptr).to_string_lossy().into_owned();
            let _ = (api.AllocatorFree)(alloc, out_name_ptr.cast());

            Ok(Self {
                api,
                mem_info: global.mem_info,
                ptr: session,
                input_names,
                output0_name: CString::new(out_name_str).unwrap(),
            })
        }
    }

    fn has_input(&self, name: &str) -> bool {
        self.input_names.iter().any(|s| s == name)
    }

    fn run_f32_output0(
        &mut self,
        inputs: &[(&str, OrtTensorSlice<'_>)],
    ) -> Result<(Vec<i64>, Vec<f32>)> {
        let api = self.api;
        unsafe {
            let mut c_in_names = Vec::with_capacity(inputs.len());
            let mut scoped_vals = Vec::with_capacity(inputs.len());

            for &(name, ref slice) in inputs {
                c_in_names.push(CString::new(name)?);
                let mut val_ptr: *mut ort_sys::OrtValue = ptr::null_mut();
                match slice {
                    OrtTensorSlice::I64 { shape, data } => {
                        check_ort_status(
                            api,
                            (api.CreateTensorWithDataAsOrtValue)(
                                self.mem_info,
                                (data.as_ptr() as *mut i64).cast(),
                                std::mem::size_of_val(*data),
                                shape.as_ptr(),
                                shape.len(),
                                ort_sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                                &mut val_ptr,
                            ),
                        )
                        .map_err(|e| anyhow!("CreateTensor i64 ({name}): {e}"))?;
                    }
                    OrtTensorSlice::F32 { shape, data } => {
                        check_ort_status(
                            api,
                            (api.CreateTensorWithDataAsOrtValue)(
                                self.mem_info,
                                (data.as_ptr() as *mut f32).cast(),
                                std::mem::size_of_val(*data),
                                shape.as_ptr(),
                                shape.len(),
                                ort_sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                                &mut val_ptr,
                            ),
                        )
                        .map_err(|e| anyhow!("CreateTensor f32 ({name}): {e}"))?;
                    }
                }
                scoped_vals.push(ScopedOrtValue { api, ptr: val_ptr });
            }

            let in_name_ptrs: Vec<*const core::ffi::c_char> =
                c_in_names.iter().map(|s| s.as_ptr()).collect();
            let in_val_ptrs: Vec<*const ort_sys::OrtValue> =
                scoped_vals.iter().map(|v| v.ptr as *const _).collect();
            let out_name_ptr = self.output0_name.as_ptr();
            let mut out_val_ptr: *mut ort_sys::OrtValue = ptr::null_mut();

            check_ort_status(
                api,
                (api.Run)(
                    self.ptr,
                    ptr::null(),
                    in_name_ptrs.as_ptr(),
                    in_val_ptrs.as_ptr(),
                    inputs.len(),
                    &out_name_ptr,
                    1,
                    &mut out_val_ptr,
                ),
            )
            .map_err(|e| anyhow!("ORT Run failed: {e}"))?;

            let out_val = ScopedOrtValue {
                api,
                ptr: out_val_ptr,
            };

            let mut shape_info: *mut ort_sys::OrtTensorTypeAndShapeInfo = ptr::null_mut();
            check_ort_status(
                api,
                (api.GetTensorTypeAndShape)(out_val.ptr, &mut shape_info),
            )
            .map_err(|e| anyhow!("GetTensorTypeAndShape: {e}"))?;

            let mut ndim = 0usize;
            let dim_res = check_ort_status(api, (api.GetDimensionsCount)(shape_info, &mut ndim));
            if let Err(e) = dim_res {
                (api.ReleaseTensorTypeAndShapeInfo)(shape_info);
                return Err(anyhow!("GetDimensionsCount: {e}"));
            }
            let mut dims = vec![0i64; ndim];
            let get_dims_res = check_ort_status(
                api,
                (api.GetDimensions)(shape_info, dims.as_mut_ptr(), ndim),
            );
            (api.ReleaseTensorTypeAndShapeInfo)(shape_info);
            get_dims_res.map_err(|e| anyhow!("GetDimensions: {e}"))?;

            let mut elem_count = 1usize;
            for &d in &dims {
                if d <= 0 {
                    return Err(anyhow!("non-positive output tensor dim in {dims:?}"));
                }
                elem_count = elem_count.saturating_mul(d as usize);
            }

            let mut raw_data: *mut core::ffi::c_void = ptr::null_mut();
            check_ort_status(api, (api.GetTensorMutableData)(out_val.ptr, &mut raw_data))
                .map_err(|e| anyhow!("GetTensorMutableData: {e}"))?;
            let slice = std::slice::from_raw_parts(raw_data.cast::<f32>(), elem_count);
            Ok((dims, slice.to_vec()))
        }
    }
}

struct EmbeddingCache {
    map: HashMap<[u8; 32], Vec<f32>>,
    order: VecDeque<[u8; 32]>,
    cap: usize,
}

impl EmbeddingCache {
    fn new(cap: usize) -> Self {
        Self {
            map: HashMap::with_capacity(cap),
            order: VecDeque::with_capacity(cap),
            cap,
        }
    }

    fn get(&mut self, key: &[u8; 32]) -> Option<Vec<f32>> {
        let hit = self.map.get(key).cloned()?;
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(*key);
        }
        Some(hit)
    }

    fn insert(&mut self, key: [u8; 32], emb: Vec<f32>) {
        if self.map.contains_key(&key) {
            self.map.insert(key, emb);
            return;
        }
        while self.order.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key);
        self.map.insert(key, emb);
    }
}

struct BgeEncoderHead {
    session: Mutex<OrtSession>,
    tokenizer: HfTokenizer,
    wants_token_type_ids: bool,
    cache: Mutex<EmbeddingCache>,
}

impl BgeEncoderHead {
    fn load(global: &'static OrtGlobal, model_path: &Path, tokenizer_path: &Path) -> Result<Self> {
        let tokenizer = HfTokenizer::from_file(tokenizer_path, 512)?;
        let session = OrtSession::load(global, model_path)?;
        let wants_token_type_ids = session.has_input("token_type_ids");
        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            wants_token_type_ids,
            cache: Mutex::new(EmbeddingCache::new(BGE_MEMORY_CACHE_MAX_ENTRIES)),
        })
    }

    fn tokenizer(&self) -> &HfTokenizer {
        &self.tokenizer
    }

    fn sequence_cache_key(seq: &[i64]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update((seq.len() as u32).to_le_bytes());
        for &id in seq {
            h.update(id.to_le_bytes());
        }
        h.finalize().into()
    }

    fn encode_segment(&self, text: &str, kind: SegmentKind) -> Result<Vec<f32>> {
        if text.is_empty() {
            return Err(anyhow!("empty segment passed to BGE encoder"));
        }
        let content = super::opensquilla::truncate_content_tokens(
            kind,
            &self.tokenizer.encode_content_ids(text),
            BGE_MAX_CONTENT_TOKENS,
        );
        let mut sequence = Vec::with_capacity(content.len() + 2);
        sequence.push(self.tokenizer.cls_token_id());
        sequence.extend_from_slice(&content);
        sequence.push(self.tokenizer.sep_token_id());

        let cache_key = Self::sequence_cache_key(&sequence);
        if let Ok(mut cache) = self.cache.lock() {
            if let Some(hit) = cache.get(&cache_key) {
                return Ok(hit);
            }
        }

        let width = BGE_MAX_CONTENT_TOKENS + 2;
        let pad_id = self.tokenizer.pad_token_id();
        let mut input_ids = vec![pad_id; width];
        let mut attention_mask = vec![0i64; width];
        let token_type_ids = vec![0i64; width];
        input_ids[..sequence.len()].copy_from_slice(&sequence);
        for m in &mut attention_mask[..sequence.len()] {
            *m = 1;
        }

        let shape_2d = [1i64, width as i64];
        let mut inputs = Vec::with_capacity(3);
        inputs.push((
            "input_ids",
            OrtTensorSlice::I64 {
                shape: &shape_2d,
                data: &input_ids,
            },
        ));
        inputs.push((
            "attention_mask",
            OrtTensorSlice::I64 {
                shape: &shape_2d,
                data: &attention_mask,
            },
        ));
        if self.wants_token_type_ids {
            inputs.push((
                "token_type_ids",
                OrtTensorSlice::I64 {
                    shape: &shape_2d,
                    data: &token_type_ids,
                },
            ));
        }

        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow!("BGE session mutex poisoned"))?;
        let (dims, data) = session.run_f32_output0(&inputs)?;
        let hidden = match dims.as_slice() {
            [_, _, h] if *h > 0 => *h as usize,
            [_, h] if *h > 0 => *h as usize,
            _ => return Err(anyhow!("unexpected BGE output shape: {dims:?}")),
        };
        if data.len() < hidden {
            return Err(anyhow!(
                "BGE output buffer shorter than hidden dim {hidden}"
            ));
        }

        let mut pooled = data[..hidden].to_vec();
        l2_normalize(&mut pooled);

        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(cache_key, pooled.clone());
        }
        Ok(pooled)
    }
}

struct Bert60IntentHead {
    session: Mutex<OrtSession>,
    temperature: f64,
}

impl Bert60IntentHead {
    fn load(
        global: &'static OrtGlobal,
        model_path: &Path,
        calibration_path: &Path,
    ) -> Result<Self> {
        let cal_raw = fs::read_to_string(calibration_path)?;
        let cal_val: serde_json::Value = serde_json::from_str(&cal_raw)?;
        let temperature = cal_val
            .get("temperature")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| anyhow!("intent calibration.json missing temperature"))?;
        let session = OrtSession::load(global, model_path)?;
        Ok(Self {
            session: Mutex::new(session),
            temperature,
        })
    }

    fn predict(
        &self,
        tokenizer: &HfTokenizer,
        preprocess: &PreprocessBundle,
        input: &RouterInput,
        rules48: &[f32; 48],
    ) -> Result<(Intent, [f64; 3])> {
        let (ids, mask, num88) = prepare_intent_inputs(tokenizer, preprocess, input, rules48);
        let shape_seg = [1i64, 3, 128];
        let shape_num = [1i64, NUMERIC_DIM as i64];

        let inputs = [
            (
                "input_ids",
                OrtTensorSlice::I64 {
                    shape: &shape_seg,
                    data: &ids,
                },
            ),
            (
                "attention_mask",
                OrtTensorSlice::I64 {
                    shape: &shape_seg,
                    data: &mask,
                },
            ),
            (
                "numeric88",
                OrtTensorSlice::F32 {
                    shape: &shape_num,
                    data: &num88,
                },
            ),
        ];

        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow!("BERT-60 intent session mutex poisoned"))?;
        let (_dims, raw_logits) = session.run_f32_output0(&inputs)?;
        if raw_logits.len() < 3 {
            return Err(anyhow!(
                "BERT-60 returned {} logits, expected 3",
                raw_logits.len()
            ));
        }
        let logits_f64 = [
            raw_logits[0] as f64,
            raw_logits[1] as f64,
            raw_logits[2] as f64,
        ];
        if !logits_f64.iter().all(|v| v.is_finite()) {
            return Err(anyhow!("BERT-60 returned non-finite logits"));
        }
        let cal = apply_temperature(&logits_f64, self.temperature);
        let probs = [cal[0], cal[1], cal[2]]; // [new_task, continue, redo]

        // Exact OpenSquilla tie-break priority: max(("continue", "redo", "new_task"), key=intent.__getitem__)
        let candidates = [
            (Intent::Continue, probs[1]),
            (Intent::Redo, probs[2]),
            (Intent::NewTask, probs[0]),
        ];
        let mut best_intent = candidates[0].0;
        let mut best_prob = candidates[0].1;
        for &(cand, p) in &candidates[1..] {
            if p > best_prob {
                best_prob = p;
                best_intent = cand;
            }
        }
        Ok((best_intent, probs))
    }
}

#[derive(Debug, Clone)]
pub struct OpensquillaPrediction {
    /// Raw classifier argmax (`max(("continue", "redo", "new_task"), key=intent.__getitem__)`),
    /// matching `LightGBMRouterModel.predict().intent_decision`.
    pub intent: Intent,
    /// Online policy intent after OpenSquilla `intent_thresholds_v1` (`model_policy.py::_threshold_intent`).
    pub policy_intent: Intent,
    pub intent_probs: [f64; 3], // [new_task, continue, redo]
    pub tier: Tier,
    pub tier_probs: [f32; 4], // [C0, C1, C2, C3]
    pub tier_confidence: f32,
}

struct LoadedOpensquilla {
    bge: BgeEncoderHead,
    intent: Bert60IntentHead,
    tier: LightGbmTierModel,
    preprocess: PreprocessBundle,
}

impl LoadedOpensquilla {
    /// Unconditional dual-head prediction matching `LightGBMRouterModel.predict()` in OpenSquilla.
    fn predict(&self, input: &RouterInput) -> Result<OpensquillaPrediction> {
        let canon_cur = canonicalize_text(&input.current_request);
        if canon_cur.is_empty() {
            return Err(anyhow!("current_request is empty after canonicalization"));
        }

        let emb512 = self
            .bge
            .encode_segment(&canon_cur, SegmentKind::CurrentRequest)?;
        let pca64 = self.preprocess.project_pca64(&emb512)?;
        let (tier_features, rules48) =
            build_current_only_tier380(&canon_cur, &pca64, &self.preprocess);

        let (intent, intent_probs) =
            self.intent
                .predict(self.bge.tokenizer(), &self.preprocess, input, &rules48)?;
        let policy_intent = if input.active_tier.is_none() {
            Intent::NewTask
        } else {
            threshold_intent_v1(&intent_probs)
        };
        let (tier, tier_probs, tier_confidence) = self.tier.predict(&tier_features);

        Ok(OpensquillaPrediction {
            intent,
            policy_intent,
            intent_probs,
            tier,
            tier_probs,
            tier_confidence,
        })
    }

    /// Online routing policy matching OpenSquilla `model_policy.py::decide_model_tier` (`four-tier-intent-policy.v1`):
    /// 1. Cold start (`active_tier == None`): `intent = NewTask` (`no_active_task`), skips BERT-60, runs Tier Head only.
    /// 2. Active session (`active_tier == Some(prev)`): runs BERT-60 + `intent_thresholds_v1`
    ///    (`p_redo >= 0.25 && p_redo > p_new => Redo`, `p_new >= 0.01 => NewTask`, else `Continue`).
    ///    - `Continue` / `Redo`: skips BGE + LightGBM Tier Head (`tier_classified = false`).
    ///    - `NewTask`: runs BGE + LightGBM Tier Head reusing `rules48` (`tier_classified = true`).
    fn classify_online(
        &self,
        input: &RouterInput,
        new_task_threshold: f64,
        redo_threshold: f64,
    ) -> Result<ClassifierOutput> {
        let canon_cur = canonicalize_text(&input.current_request);
        if canon_cur.is_empty() {
            return Err(anyhow!("current_request is empty after canonicalization"));
        }

        let Some(prev_tier) = input.active_tier else {
            let emb512 = self
                .bge
                .encode_segment(&canon_cur, SegmentKind::CurrentRequest)?;
            let pca64 = self.preprocess.project_pca64(&emb512)?;
            let (tier_features, _rules48) =
                build_current_only_tier380(&canon_cur, &pca64, &self.preprocess);
            let (tier, tier_probs, tier_confidence) = self.tier.predict(&tier_features);

            let reason = format!(
                "OpenSquilla: {}(p={:.2}) [C0={:.2},C1={:.2},C2={:.2},C3={:.2}] · intent=new_task(no_active_task)",
                tier.as_str(),
                tier_confidence,
                tier_probs[0],
                tier_probs[1],
                tier_probs[2],
                tier_probs[3],
            );

            return Ok(ClassifierOutput {
                intent: Intent::NewTask,
                tier,
                probs: tier_probs,
                intent_probs: None,
                confidence: tier_confidence,
                tier_classified: true,
                engine: RouteEngine::OpensquillaDualHead,
                reason,
            });
        };

        let rules48 = extract_rules48(&canon_cur);
        let (raw_argmax, intent_probs) =
            self.intent
                .predict(self.bge.tokenizer(), &self.preprocess, input, &rules48)?;
        let policy_intent =
            threshold_intent_with(&intent_probs, new_task_threshold, redo_threshold);
        let intent_probs_f32 = Some([
            intent_probs[0] as f32,
            intent_probs[1] as f32,
            intent_probs[2] as f32,
        ]);

        match policy_intent {
            Intent::Continue | Intent::Redo => {
                let next_tier = if policy_intent == Intent::Redo {
                    prev_tier.step_up()
                } else {
                    prev_tier
                };
                let intent_conf = match raw_argmax {
                    Intent::NewTask => intent_probs[0],
                    Intent::Continue => intent_probs[1],
                    Intent::Redo | Intent::ToolLoop => intent_probs[2],
                } as f32;

                let reason = format!(
                    "OpenSquilla: {}({} -> {}) · intent={}(new={:.3},cont={:.3},redo={:.3})",
                    next_tier.as_str(),
                    prev_tier.as_str(),
                    next_tier.as_str(),
                    policy_intent.as_str(),
                    intent_probs[0],
                    intent_probs[1],
                    intent_probs[2],
                );

                Ok(ClassifierOutput {
                    intent: policy_intent,
                    tier: next_tier,
                    probs: super::fastpath::one_hot(next_tier, intent_conf.clamp(0.25, 1.0)),
                    intent_probs: intent_probs_f32,
                    confidence: intent_conf,
                    tier_classified: false,
                    engine: RouteEngine::OpensquillaDualHead,
                    reason,
                })
            }
            Intent::NewTask | Intent::ToolLoop => {
                let emb512 = self
                    .bge
                    .encode_segment(&canon_cur, SegmentKind::CurrentRequest)?;
                let pca64 = self.preprocess.project_pca64(&emb512)?;
                let tier_features = build_current_only_tier380_with_rules48(
                    &canon_cur,
                    &pca64,
                    &self.preprocess,
                    &rules48,
                );
                let (tier, tier_probs, tier_confidence) = self.tier.predict(&tier_features);

                let reason = format!(
                    "OpenSquilla: {}(p={:.2}) [C0={:.2},C1={:.2},C2={:.2},C3={:.2}] · intent=new_task(new={:.3},cont={:.3},redo={:.3})",
                    tier.as_str(),
                    tier_confidence,
                    tier_probs[0],
                    tier_probs[1],
                    tier_probs[2],
                    tier_probs[3],
                    intent_probs[0],
                    intent_probs[1],
                    intent_probs[2],
                );

                Ok(ClassifierOutput {
                    intent: Intent::NewTask,
                    tier,
                    probs: tier_probs,
                    intent_probs: intent_probs_f32,
                    confidence: tier_confidence,
                    tier_classified: true,
                    engine: RouteEngine::OpensquillaDualHead,
                    reason,
                })
            }
        }
    }
}

/// Authorized OpenSquilla Production Dual-Head Classifier (`router-bert60-int8-intent-lightgbm-tier-v1`).
/// Executes 100% natively in Rust (zero Python runtime):
/// - Intent Head: BERT-60 INT8 (`[1, 3, 128]` segments + `StandardScaler` `numeric88`, temperature `1.3493`)
/// - Tier Head: `bge-small-zh-v1.5` ONNX + `PCA64` + `CharWB TF-IDF` + `SVD100` + `Rules48` -> 8,000-tree LightGBM (`temperature = 1.0909`)
/// Gracefully falls back to `HeuristicComplexityClassifier` if weights or `onnxruntime` dynamic library are absent.
pub struct OnnxDualHeadClassifier {
    manager: ModelManager,
    loaded: RwLock<Option<LoadedOpensquilla>>,
    fallback: HeuristicComplexityClassifier,
}

impl OnnxDualHeadClassifier {
    pub fn new(manager: ModelManager) -> Self {
        let inst = Self {
            manager,
            loaded: RwLock::new(None),
            fallback: HeuristicComplexityClassifier,
        };
        if let Err(e) = inst.reload() {
            tracing::debug!("OpenSquilla models not yet active (using heuristic fallback): {e}");
        }
        inst
    }

    pub fn manager(&self) -> &ModelManager {
        &self.manager
    }

    pub fn active_engine_name(&self) -> &'static str {
        let Ok(guard) = self.loaded.read() else {
            return "heuristic";
        };
        if guard.is_some() {
            "opensquilla_dual_head"
        } else {
            "heuristic"
        }
    }

    pub fn overview(&self) -> ModelsOverview {
        self.manager.overview(self.active_engine_name())
    }

    pub fn predict_opensquilla(&self, input: &RouterInput) -> Result<OpensquillaPrediction> {
        let guard = self
            .loaded
            .read()
            .map_err(|_| anyhow!("OpenSquilla classifier RwLock poisoned"))?;
        let model = guard
            .as_ref()
            .ok_or_else(|| anyhow!("OpenSquilla dual-head bundle is not loaded"))?;
        model.predict(input)
    }

    /// Hot-reload ONNX Runtime dynamic library and OpenSquilla frozen bundle from disk without restarting gateway.
    pub fn reload(&self) -> Result<&'static str> {
        if !self.manager.all_ready() {
            if let Ok(mut guard) = self.loaded.write() {
                *guard = None;
            }
            return Ok("heuristic");
        }

        self.manager.verify_manifest_if_present()?;
        let global = get_ort_global(&self.manager.runtime_dylib_path())?;

        let preprocess = PreprocessBundle::from_file(&self.manager.preprocess_bin_path())?;
        let bge = BgeEncoderHead::load(
            global,
            &self.manager.bge_onnx_path(),
            &self.manager.bge_tokenizer_path(),
        )?;
        let intent = Bert60IntentHead::load(
            global,
            &self.manager.intent_onnx_path(),
            &self.manager.intent_calibration_path(),
        )?;
        let tier = LightGbmTierModel::from_gzip_file(
            &self.manager.tier_lgb_path(),
            &self.manager.tier_calibration_path(),
        )?;

        tracing::info!(
            "Loaded authorized OpenSquilla Dual-Head Router ({})",
            super::opensquilla::MODEL_SET_ID
        );

        if let Ok(mut guard) = self.loaded.write() {
            *guard = Some(LoadedOpensquilla {
                bge,
                intent,
                tier,
                preprocess,
            });
        }

        Ok(self.active_engine_name())
    }
}

impl SemanticClassifier for OnnxDualHeadClassifier {
    fn name(&self) -> &'static str {
        self.active_engine_name()
    }

    fn classify(&self, input: &RouterInput, flags: &RouteFlags) -> ClassifierOutput {
        self.classify_with_thresholds(
            input,
            flags,
            DEFAULT_INTENT_NEW_TASK_THRESHOLD,
            DEFAULT_INTENT_REDO_THRESHOLD,
        )
    }

    fn classify_with_config(
        &self,
        input: &RouterInput,
        flags: &RouteFlags,
        cfg: &RoutingConfig,
    ) -> ClassifierOutput {
        self.classify_with_thresholds(
            input,
            flags,
            cfg.intent_new_task_threshold.clamp(0.01, 0.95),
            cfg.intent_redo_threshold.clamp(0.10, 0.99),
        )
    }
}

impl OnnxDualHeadClassifier {
    fn classify_with_thresholds(
        &self,
        input: &RouterInput,
        flags: &RouteFlags,
        new_task_threshold: f64,
        redo_threshold: f64,
    ) -> ClassifierOutput {
        let Ok(guard) = self.loaded.read() else {
            return self.fallback.classify(input, flags);
        };
        let Some(bundle) = guard.as_ref() else {
            return self.fallback.classify(input, flags);
        };

        match bundle.classify_online(input, new_task_threshold, redo_threshold) {
            Ok(out) => out,
            Err(e) => {
                tracing::warn!("OpenSquilla dual-head inference failed, using fallback: {e}");
                self.fallback.classify(input, flags)
            }
        }
    }
}

pub fn l2_normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::test_tempdir;
    use crate::semantic::{PreviousUsage, RouteHistoryEntry};
    use std::path::PathBuf;

    #[test]
    fn onnx_classifier_falls_back_cleanly_when_models_missing() {
        let dir = test_tempdir();
        let manager = ModelManager::new(dir.path().join("models"));
        let clf = OnnxDualHeadClassifier::new(manager);

        assert_eq!(clf.active_engine_name(), "heuristic");
        assert!(!clf.overview().all_ready);

        let out = clf.classify(
            &RouterInput {
                current_request: "帮我设计一个高并发分布式限流架构方案".into(),
                ..Default::default()
            },
            &RouteFlags {
                repo_arch: true,
                high_risk: true,
                ..Default::default()
            },
        );
        assert_eq!(out.engine, RouteEngine::Heuristic);
        assert_eq!(out.tier, Tier::C3);
    }

    #[test]
    fn opensquilla_end_to_end_dual_head_matches_golden_decisions_and_avx2_profile() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let models_dir = root.join(".rhythm-router/models");
        let assets =
            root.join("refs/opensquilla/src/opensquilla/squilla_router/lightgbm_model/assets");
        if !models_dir.join("runtime").exists() || !assets.exists() {
            return;
        }

        let manager = ModelManager::new(models_dir);
        assert!(
            manager.all_ready(),
            "staged OpenSquilla bundle must be ready"
        );

        let clf = OnnxDualHeadClassifier::new(manager);
        assert_eq!(clf.active_engine_name(), "opensquilla_dual_head");
        assert!(clf.overview().all_ready);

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

            let active_tier = raw_in
                .get("active_route_tier")
                .and_then(|x| x.as_str())
                .and_then(Tier::from_str_lossy)
                .or_else(|| route_history.last().map(|e| e.tier));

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
                active_tier,
                context_tokens_est: intent_context_tokens_est.unwrap_or(0),
                intent_context_tokens_est,
                ..Default::default()
            };

            let pred = clf
                .predict_opensquilla(&input)
                .expect("predict_opensquilla");
            let exp_decision = case["decision"].as_str().unwrap();
            assert_eq!(
                pred.intent.as_str(),
                exp_decision,
                "{name}: intent decision mismatch"
            );

            // Verify OpenSquilla `four-tier-intent-policy.v1` (`model_policy.py::_threshold_intent`):
            // - Cold start (`active_tier == None`) => `new_task`
            // - `p_redo >= 0.25 && p_redo > p_new` => `redo`
            // - `p_new >= 0.01` => `new_task` (critical on `long_three_segments` & `unicode_normalization`!)
            // - else => `continue`
            let exp_policy_intent = if input.active_tier.is_none() {
                "new_task"
            } else if pred.intent_probs[2] >= 0.25 && pred.intent_probs[2] > pred.intent_probs[0] {
                "redo"
            } else if pred.intent_probs[0] >= 0.01 {
                "new_task"
            } else {
                "continue"
            };
            assert_eq!(
                pred.policy_intent.as_str(),
                exp_policy_intent,
                "{name}: policy_intent mismatch"
            );

            // Verify full `SemanticRouter::route` online verdict matches OpenSquilla `decide_model_tier`
            let router = crate::semantic::SemanticRouter::new(std::sync::Arc::new({
                let m = ModelManager::new(root.join(".rhythm-router/models"));
                OnnxDualHeadClassifier::new(m)
            }));
            let mut online_cfg = crate::models::RoutingConfig::default();
            online_cfg.fastpath.large_context_c2_floor_tokens = 999_999; // isolate pure semantic policy
                                                                         // Verify strict OpenSquilla native v1 thresholds (0.01 / 0.25) against golden vectors
            online_cfg.intent_new_task_threshold = 0.01;
            online_cfg.intent_redo_threshold = 0.25;
            let verdict = router.route(&input, &online_cfg);
            assert_eq!(
                verdict.intent.as_str(),
                exp_policy_intent,
                "{name}: online SemanticRouter intent mismatch"
            );
            match verdict.intent {
                Intent::Continue => {
                    assert_eq!(verdict.raw_tier, input.active_tier.unwrap());
                    assert!(!verdict.tier_classified);
                }
                Intent::Redo => {
                    assert_eq!(verdict.raw_tier, input.active_tier.unwrap().step_up());
                    assert!(!verdict.tier_classified);
                }
                Intent::NewTask | Intent::ToolLoop => {
                    assert_eq!(verdict.raw_tier, pred.tier);
                    assert!(verdict.tier_classified);
                }
            }

            if name == "cold_start_zh" || name == "code_debug" {
                let exp_tier = &p_case["tier_probabilities"];
                let mut max_tier_diff = 0.0f32;
                for (i, label) in ["C0", "C1", "C2", "C3"].iter().enumerate() {
                    let exp_p = exp_tier[label].as_f64().unwrap() as f32;
                    let diff = (pred.tier_probs[i] - exp_p).abs();
                    max_tier_diff = max_tier_diff.max(diff);
                    assert!(
                        diff < 1e-4,
                        "{name}: tier {label} prob mismatch: {} vs {}",
                        pred.tier_probs[i],
                        exp_p
                    );
                }
                println!(
                    "[TIER PARITY] {name}: rust={:?} ref=[{:.6}, {:.6}, {:.6}, {:.6}] max_abs_diff={:.3e} -> {}",
                    pred.tier_probs,
                    exp_tier["C0"].as_f64().unwrap(),
                    exp_tier["C1"].as_f64().unwrap(),
                    exp_tier["C2"].as_f64().unwrap(),
                    exp_tier["C3"].as_f64().unwrap(),
                    max_tier_diff,
                    pred.tier.as_str()
                );
            }

            let exp_avx2 = &case["runtime_probabilities"]["x86_avx2"];
            let d_new = (pred.intent_probs[0] - exp_avx2["new_task"].as_f64().unwrap()).abs();
            let d_cont = (pred.intent_probs[1] - exp_avx2["continue"].as_f64().unwrap()).abs();
            let d_redo = (pred.intent_probs[2] - exp_avx2["redo"].as_f64().unwrap()).abs();
            let max_intent_diff = d_new.max(d_cont).max(d_redo);
            println!(
                "[INTENT PARITY] {name}: rust=[{:.6}, {:.6}, {:.6}] ref_avx2=[{:.6}, {:.6}, {:.6}] max_abs_diff={:.3e} argmax={} policy={}",
                pred.intent_probs[0],
                pred.intent_probs[1],
                pred.intent_probs[2],
                exp_avx2["new_task"].as_f64().unwrap(),
                exp_avx2["continue"].as_f64().unwrap(),
                exp_avx2["redo"].as_f64().unwrap(),
                max_intent_diff,
                pred.intent.as_str(),
                pred.policy_intent.as_str(),
            );
            let tol = if cfg!(target_arch = "x86_64") {
                1e-6
            } else {
                0.05
            };
            assert!(
                d_new < tol,
                "{name}: new_task prob drifted: {} vs {}",
                pred.intent_probs[0],
                exp_avx2["new_task"]
            );
            assert!(
                d_cont < tol,
                "{name}: continue prob drifted: {} vs {}",
                pred.intent_probs[1],
                exp_avx2["continue"]
            );
            assert!(
                d_redo < tol,
                "{name}: redo prob drifted: {} vs {}",
                pred.intent_probs[2],
                exp_avx2["redo"]
            );
        }
    }
}
