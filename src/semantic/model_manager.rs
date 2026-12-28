use super::opensquilla::{MANIFEST_SHA256_HEX, MODEL_SET_ID};
use anyhow::{anyhow, Context, Result};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

// ORT 1.20.1 matches OpenSquilla's official 1.24.4 golden vectors bit-for-bit (0.000e0)
// without ORT 1.22+'s setupapi.dll/dxgi.dll headless Windows crash or 1.27.0 kernel drift.
pub const ORT_NUGET_VERSION: &str = "1.20.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetStatus {
    pub id: String,
    pub label: String,
    pub license: String,
    pub repo_or_source: String,
    pub ready: bool,
    pub size_bytes: u64,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub state: String, // idle | downloading | ready | error
    pub current_asset: Option<String>,
    pub progress_pct: f32,
    pub bytes_downloaded: u64,
    pub bytes_total: u64,
    pub error: Option<String>,
}

impl Default for DownloadProgress {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            current_asset: None,
            progress_pct: 0.0,
            bytes_downloaded: 0,
            bytes_total: 0,
            error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsOverview {
    pub models_dir: String,
    pub active_engine: String,
    pub all_ready: bool,
    pub runtime_ready: bool,
    pub intent_ready: bool,
    pub complexity_ready: bool,
    pub assets: Vec<AssetStatus>,
    pub download: DownloadProgress,
}

#[derive(Clone)]
pub struct ModelManager {
    models_dir: PathBuf,
    download: Arc<RwLock<DownloadProgress>>,
}

impl ModelManager {
    pub fn new(models_dir: PathBuf) -> Self {
        Self {
            models_dir,
            download: Arc::new(RwLock::new(DownloadProgress::default())),
        }
    }

    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    /// Locates read-only pre-bundled models shipped alongside the installed desktop binary
    /// (e.g. `<install_dir>/models/` on Windows NSIS or `<bundle>/resources/models/`).
    fn bundled_models_dir() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let exe_dir = exe.parent()?;
        for cand in [
            exe_dir.join("models"),
            exe_dir.join("resources").join("models"),
        ] {
            if cand.is_dir() {
                return Some(cand);
            }
        }
        None
    }

    /// Resolves a model/runtime asset path with zero-copy bundled fallback:
    /// 1) Writable user models dir (`~/.rhythm-router/models/<rel>`) if present & non-empty
    /// 2) Pre-bundled installer resource dir (`<exe_dir>/models/<rel>`) if present & non-empty
    /// 3) Default target path under writable user models dir
    fn resolve_asset(&self, rel: &str) -> PathBuf {
        let user_path = self.models_dir.join(rel);
        if file_non_empty(&user_path) {
            return user_path;
        }
        if let Some(bundled) = Self::bundled_models_dir() {
            let bundled_path = bundled.join(rel);
            if file_non_empty(&bundled_path) {
                return bundled_path;
            }
        }
        user_path
    }

    pub fn runtime_dylib_path(&self) -> PathBuf {
        if let Ok(custom) = std::env::var("ORT_DYLIB_PATH") {
            let p = PathBuf::from(custom);
            if p.exists() {
                return p;
            }
        }
        let rel = format!("runtime/{}", platform_ort_dylib_name());
        self.resolve_asset(&rel)
    }

    pub fn opensquilla_dir(&self) -> PathBuf {
        self.models_dir.join("opensquilla")
    }

    pub fn opensquilla_manifest_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/model_manifest.json")
    }

    pub fn bge_onnx_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/bge/model.onnx")
    }

    pub fn bge_tokenizer_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/bge/tokenizer.json")
    }

    pub fn intent_onnx_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/intent/model.int8.onnx")
    }

    pub fn intent_calibration_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/intent/calibration.json")
    }

    pub fn tier_lgb_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/tier/model.txt.gz")
    }

    pub fn tier_calibration_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/tier/calibration.json")
    }

    pub fn preprocess_bin_path(&self) -> PathBuf {
        self.resolve_asset("opensquilla/preprocess/opensquilla_preprocess.bin")
    }

    pub fn runtime_ready(&self) -> bool {
        file_non_empty(&self.runtime_dylib_path())
    }

    pub fn intent_ready(&self) -> bool {
        file_non_empty(&self.intent_onnx_path())
            && file_non_empty(&self.intent_calibration_path())
            && file_non_empty(&self.bge_tokenizer_path())
            && file_non_empty(&self.preprocess_bin_path())
    }

    pub fn complexity_ready(&self) -> bool {
        file_non_empty(&self.bge_onnx_path())
            && file_non_empty(&self.bge_tokenizer_path())
            && file_non_empty(&self.tier_lgb_path())
            && file_non_empty(&self.tier_calibration_path())
            && file_non_empty(&self.preprocess_bin_path())
    }

    pub fn all_ready(&self) -> bool {
        self.runtime_ready() && self.intent_ready() && self.complexity_ready()
    }

    /// Auto-stage authorized OpenSquilla weights + local ONNX Runtime into `self.models_dir`
    /// if a bundled or workspace copy exists on disk.
    /// Skips copying when all assets are already ready (including zero-copy bundled installer weights).
    pub fn auto_stage_local_bundle(&self) -> Result<bool> {
        if self.all_ready() {
            return Ok(false);
        }
        let mut staged_any = false;
        let dst_runtime = self
            .models_dir
            .join("runtime")
            .join(platform_ort_dylib_name());
        let dst_sq = self.models_dir.join("opensquilla");

        // Candidate roots where pre-bundled OpenSquilla assets or workspace refs may live
        let mut candidate_roots: Vec<PathBuf> = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            candidate_roots.push(cwd);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidate_roots.push(dir.to_path_buf());
                if let Some(p2) = dir.parent().and_then(|p| p.parent()) {
                    candidate_roots.push(p2.to_path_buf());
                }
            }
        }

        for root in candidate_roots {
            // 1. Check if `<root>/assets/models` (repo checkout) or `<root>/.rhythm-router/models`
            //    already has staged files we can copy
            for alt_models in [
                root.join("assets").join("models"),
                root.join(".rhythm-router").join("models"),
            ] {
                if alt_models == self.models_dir || !alt_models.exists() {
                    continue;
                }
                let alt_rt = alt_models.join("runtime").join(platform_ort_dylib_name());
                if !self.runtime_ready() && file_non_empty(&alt_rt) {
                    copy_if_needed(&alt_rt, &dst_runtime)?;
                    staged_any = true;
                }
                let alt_sq = alt_models.join("opensquilla");
                if alt_sq.exists() && (!self.intent_ready() || !self.complexity_ready()) {
                    for rel in [
                        "model_manifest.json",
                        "bge/model.onnx",
                        "bge/tokenizer.json",
                        "intent/model.int8.onnx",
                        "intent/calibration.json",
                        "tier/model.txt.gz",
                        "tier/calibration.json",
                        "preprocess/opensquilla_preprocess.bin",
                    ] {
                        let src = alt_sq.join(rel);
                        let dst = dst_sq.join(rel);
                        if file_non_empty(&src) && !file_non_empty(&dst) {
                            copy_if_needed(&src, &dst)?;
                            staged_any = true;
                        }
                    }
                }
            }

            // 2. Check if `<root>/refs/opensquilla` + `<root>/assets/opensquilla/opensquilla_preprocess.bin` exist
            let sq_ref = root
                .join("refs")
                .join("opensquilla")
                .join("src")
                .join("opensquilla")
                .join("squilla_router");
            let pre_asset = root
                .join("assets")
                .join("opensquilla")
                .join("opensquilla_preprocess.bin");
            if sq_ref.exists() && (!self.intent_ready() || !self.complexity_ready()) {
                let assets_root = sq_ref.join("lightgbm_model").join("assets");
                let bge_root = sq_ref
                    .join("models")
                    .join("v4.2_phase3_inference")
                    .join("bge_onnx");
                let pairs = [
                    (
                        assets_root.join("model_manifest.json"),
                        dst_sq.join("model_manifest.json"),
                    ),
                    (bge_root.join("model.onnx"), dst_sq.join("bge/model.onnx")),
                    (
                        bge_root.join("tokenizer.json"),
                        dst_sq.join("bge/tokenizer.json"),
                    ),
                    (
                        assets_root.join("intent/model.int8.onnx"),
                        dst_sq.join("intent/model.int8.onnx"),
                    ),
                    (
                        assets_root.join("intent/calibration.json"),
                        dst_sq.join("intent/calibration.json"),
                    ),
                    (
                        assets_root.join("tier/model.txt.gz"),
                        dst_sq.join("tier/model.txt.gz"),
                    ),
                    (
                        assets_root.join("tier/calibration.json"),
                        dst_sq.join("tier/calibration.json"),
                    ),
                    (
                        pre_asset,
                        dst_sq.join("preprocess/opensquilla_preprocess.bin"),
                    ),
                ];
                for (src, dst) in pairs {
                    if file_non_empty(&src) && !file_non_empty(&dst) {
                        copy_if_needed(&src, &dst)?;
                        staged_any = true;
                    }
                }
            }
        }

        Ok(staged_any)
    }

    pub fn verify_manifest_if_present(&self) -> Result<()> {
        let manifest_path = self.opensquilla_manifest_path();
        if !manifest_path.exists() {
            return Ok(());
        }
        let raw = fs::read(&manifest_path)?;
        let mut hasher = Sha256::new();
        hasher.update(&raw);
        let got = format!("{:x}", hasher.finalize());
        if got != MANIFEST_SHA256_HEX {
            return Err(anyhow!(
                "OpenSquilla model_manifest.json SHA-256 mismatch: expected {MANIFEST_SHA256_HEX}, got {got}"
            ));
        }
        Ok(())
    }

    pub fn progress(&self) -> DownloadProgress {
        self.download.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn overview(&self, active_engine: &str) -> ModelsOverview {
        let rt_path = self.runtime_dylib_path();
        let runtime_ready = self.runtime_ready();
        let intent_ready = self.intent_ready();
        let complexity_ready = self.complexity_ready();

        let intent_bytes = file_size(&self.intent_onnx_path())
            + file_size(&self.intent_calibration_path())
            + file_size(&self.preprocess_bin_path());
        let tier_bytes = file_size(&self.bge_onnx_path())
            + file_size(&self.bge_tokenizer_path())
            + file_size(&self.tier_lgb_path())
            + file_size(&self.tier_calibration_path());

        let assets = vec![
            AssetStatus {
                id: "onnxruntime".into(),
                label: format!(
                    "ONNX Runtime v{ORT_NUGET_VERSION} ({})",
                    platform_ort_dylib_name()
                ),
                license: "MIT".into(),
                repo_or_source: format!("Microsoft.ML.OnnxRuntime/{ORT_NUGET_VERSION}"),
                ready: runtime_ready,
                size_bytes: file_size(&rt_path),
                path: rt_path.display().to_string(),
            },
            AssetStatus {
                id: "opensquilla-intent-bert60".into(),
                label: "OpenSquilla Intent Head · BERT-60 INT8 + Numeric88".into(),
                license: "OpenSquilla 授权权重".into(),
                repo_or_source: MODEL_SET_ID.into(),
                ready: intent_ready,
                size_bytes: intent_bytes,
                path: self.intent_onnx_path().display().to_string(),
            },
            AssetStatus {
                id: "opensquilla-tier-lgb380".into(),
                label: "OpenSquilla Tier Head · BGE-small + LightGBM-380".into(),
                license: "OpenSquilla 授权权重".into(),
                repo_or_source: MODEL_SET_ID.into(),
                ready: complexity_ready,
                size_bytes: tier_bytes,
                path: self.tier_lgb_path().display().to_string(),
            },
        ];

        ModelsOverview {
            models_dir: self.models_dir.display().to_string(),
            active_engine: active_engine.into(),
            all_ready: runtime_ready && intent_ready && complexity_ready,
            runtime_ready,
            intent_ready,
            complexity_ready,
            assets,
            download: self.progress(),
        }
    }

    pub fn is_downloading(&self) -> bool {
        self.download
            .read()
            .map(|g| g.state == "downloading")
            .unwrap_or(false)
    }

    /// Stage/verify authorized OpenSquilla weights and download ONNX Runtime v1.22.0 if missing.
    pub async fn download_all(
        &self,
        http: &reqwest::Client,
        _hf_mirror: Option<&str>,
    ) -> Result<()> {
        if self.is_downloading() {
            return Err(anyhow!("model download already in progress"));
        }

        self.set_progress(DownloadProgress {
            state: "downloading".into(),
            current_asset: Some("正在校验并同步 OpenSquilla 授权权重".into()),
            progress_pct: 5.0,
            bytes_downloaded: 0,
            bytes_total: 0,
            error: None,
        });

        let result = self.download_all_inner(http).await;
        match &result {
            Ok(()) => {
                self.set_progress(DownloadProgress {
                    state: "ready".into(),
                    current_asset: None,
                    progress_pct: 100.0,
                    bytes_downloaded: 0,
                    bytes_total: 0,
                    error: None,
                });
            }
            Err(e) => {
                self.set_progress(DownloadProgress {
                    state: "error".into(),
                    current_asset: None,
                    progress_pct: 0.0,
                    bytes_downloaded: 0,
                    bytes_total: 0,
                    error: Some(e.to_string()),
                });
            }
        }
        result
    }

    async fn download_all_inner(&self, http: &reqwest::Client) -> Result<()> {
        let _ = self.auto_stage_local_bundle()?;

        if !self.runtime_ready() {
            self.download_ort_runtime(http).await?;
        }

        self.verify_manifest_if_present()?;

        if !self.intent_ready() || !self.complexity_ready() {
            return Err(anyhow!(
                "未找到完整的 OpenSquilla 授权权重文件（目录：{}）。请运行 python scripts/export_opensquilla_bundle.py 同步本地授权权重。",
                self.opensquilla_dir().display()
            ));
        }

        Ok(())
    }

    async fn download_ort_runtime(&self, http: &reqwest::Client) -> Result<()> {
        let url = format!(
            "https://www.nuget.org/api/v2/package/Microsoft.ML.OnnxRuntime/{ORT_NUGET_VERSION}"
        );
        let runtime_dir = self.models_dir.join("runtime");
        fs::create_dir_all(&runtime_dir)?;
        let nupkg_tmp = runtime_dir.join("onnxruntime.nupkg.part");

        self.download_file(
            http,
            &url,
            &nupkg_tmp,
            &format!("Microsoft.ML.OnnxRuntime v{ORT_NUGET_VERSION}"),
            10.0,
            90.0,
        )
        .await?;

        let raw_zip = fs::read(&nupkg_tmp)?;
        let _ = fs::remove_file(&nupkg_tmp);

        let target_entry = platform_nuget_native_entry();
        let target_dest = runtime_dir.join(platform_ort_dylib_name());
        extract_single_zip_entry(&raw_zip, target_entry, &target_dest).with_context(|| {
            format!("failed to extract `{target_entry}` from Microsoft.ML.OnnxRuntime nupkg")
        })?;

        Ok(())
    }

    async fn download_file(
        &self,
        http: &reqwest::Client,
        url: &str,
        dest: &Path,
        label: &str,
        pct_start: f32,
        pct_end: f32,
    ) -> Result<()> {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        let resp = http
            .get(url)
            .header("user-agent", "RhythmRouter/0.1")
            .send()
            .await
            .with_context(|| format!("request failed for {url}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "download failed for {label}: HTTP {}",
                resp.status()
            ));
        }

        let total = resp.content_length().unwrap_or(0);
        let part_path = append_part_ext(dest);
        let mut file = fs::File::create(&part_path)?;
        let mut downloaded: u64 = 0;

        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.with_context(|| format!("stream interrupted for {label}"))?;
            file.write_all(&bytes)?;
            downloaded += bytes.len() as u64;

            let ratio = if total > 0 {
                (downloaded as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                0.5
            };
            let pct = pct_start + (pct_end - pct_start) * ratio;
            self.set_progress(DownloadProgress {
                state: "downloading".into(),
                current_asset: Some(label.to_string()),
                progress_pct: (pct * 10.0).round() / 10.0,
                bytes_downloaded: downloaded,
                bytes_total: total,
                error: None,
            });
        }

        file.flush()?;
        drop(file);

        if dest.exists() {
            let _ = fs::remove_file(dest);
        }
        fs::rename(&part_path, dest)?;
        Ok(())
    }

    fn set_progress(&self, p: DownloadProgress) {
        if let Ok(mut guard) = self.download.write() {
            *guard = p;
        }
    }
}

fn copy_if_needed(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = append_part_ext(dst);
    fs::copy(src, &tmp)
        .with_context(|| format!("failed to copy {} -> {}", src.display(), dst.display()))?;
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(&tmp, dst)?;
    Ok(())
}

fn extract_single_zip_entry(zip_bytes: &[u8], entry_suffix: &str, dest: &Path) -> Result<()> {
    let reader = Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(reader)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        // zip 9 returns a Result here: skip entries whose name is not valid UTF-8
        // instead of aborting the whole extraction.
        let name = match entry.name() {
            Ok(n) => n.replace('\\', "/"),
            Err(_) => continue,
        };
        if name.eq_ignore_ascii_case(entry_suffix) || name.ends_with(entry_suffix) {
            let mut buf = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut buf)?;
            let tmp = append_part_ext(dest);
            fs::write(&tmp, &buf)?;
            if dest.exists() {
                let _ = fs::remove_file(dest);
            }
            fs::rename(&tmp, dest)?;
            return Ok(());
        }
    }
    Err(anyhow!("archive did not contain {entry_suffix}"))
}

pub fn platform_ort_dylib_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "onnxruntime.dll"
    }
    #[cfg(target_os = "macos")]
    {
        "libonnxruntime.dylib"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "libonnxruntime.so"
    }
}

fn platform_nuget_native_entry() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "runtimes/win-x64/native/onnxruntime.dll"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "runtimes/win-arm64/native/onnxruntime.dll"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "runtimes/osx-arm64/native/libonnxruntime.dylib"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "runtimes/osx-x64/native/libonnxruntime.dylib"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "runtimes/linux-x64/native/libonnxruntime.so"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "runtimes/linux-arm64/native/libonnxruntime.so"
    }
}

fn append_part_ext(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn file_non_empty(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn extracts_matching_nested_entry_from_deflated_archive() {
        let payload = b"fake-onnxruntime-dll-bytes".repeat(64);
        let zip = build_zip(&[
            ("README.md", b"readme"),
            ("runtimes/win-x64/native/onnxruntime.dll", &payload),
        ]);
        let dir = crate::adapter::test_tempdir();
        let dest = dir.path().join("runtime").join("onnxruntime.dll");
        // download_ort_runtime creates the runtime dir before extracting.
        fs::create_dir_all(dest.parent().unwrap()).unwrap();

        extract_single_zip_entry(&zip, "runtimes/win-x64/native/onnxruntime.dll", &dest).unwrap();

        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(!append_part_ext(&dest).exists());
    }

    #[test]
    fn extracts_entry_written_with_backslash_separators() {
        let zip = build_zip(&[(
            "runtimes\\osx-arm64\\native\\libonnxruntime.dylib",
            b"dylib",
        )]);
        let dir = crate::adapter::test_tempdir();
        let dest = dir.path().join("libonnxruntime.dylib");

        extract_single_zip_entry(
            &zip,
            "runtimes/osx-arm64/native/libonnxruntime.dylib",
            &dest,
        )
        .unwrap();

        assert_eq!(fs::read(&dest).unwrap(), b"dylib");
    }

    #[test]
    fn missing_entry_is_an_error_and_leaves_no_destination() {
        let zip = build_zip(&[("README.md", b"readme")]);
        let dir = crate::adapter::test_tempdir();
        let dest = dir.path().join("onnxruntime.dll");

        let err = extract_single_zip_entry(&zip, "runtimes/win-x64/native/onnxruntime.dll", &dest)
            .unwrap_err();

        assert!(err.to_string().contains("archive did not contain"));
        assert!(!dest.exists());
    }

    #[test]
    fn corrupt_archive_is_an_error() {
        let dir = crate::adapter::test_tempdir();
        let dest = dir.path().join("onnxruntime.dll");

        assert!(extract_single_zip_entry(b"not a zip", "onnxruntime.dll", &dest).is_err());
        assert!(!dest.exists());
    }
}
