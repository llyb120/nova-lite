//! Nova Lite GitHub 自动增量更新引擎（纯 Rust + Win7 SP1 x64 兼容）。
//!
//! 特性：
//! - 复刻原版 Nova 的无打扰更新策略：启动 3 秒后 + 每 10 分钟静默检查并下载暂存；
//!   仅暂存校验就绪后推送 `update:available` 显示角标；每 60 秒检测空闲（无运行中会话）
//!   且存在已暂存最新版时，每个 `buildId` 每次运行仅推一次 `update:prompt`；
//!   `LATEST_DISCOVERED_BUILD` 守卫防止已下载的中间版本覆盖更新的远端版本。
//! - 组件分层增量：`exe`（`nova-lite.exe`）、`ui`（`ui/`）、`ext`（`extensions/nova-chrome/`）
//!   各自独立计算 SHA-256，只下载发生变化的组件；绝不触碰 `supermium/` 与 `runtimes/`。
//! - 二进制差分：`exe` 变化时优先匹配 `bidiff`/`bipatch` + `bzip2` 纯 Rust 差分补丁，
//!   合成后校验 SHA-256 与 PE 头；未命中或校验失败自动无缝回退 `nova-lite-exe.zip`。
//! - 纯 UI 热更新：若仅 `ui`（或 `ui` + `ext`）变化而 `exe` 不变，支持进程内原子热替换、
//!   前端刷新立即生效，无需重启 `nova-lite.exe`。
//! - 零 GitHub REST API 限流：直连 `releases/latest/download/update-manifest.json`。
//! - 100% Win7 兼容：零 `windows-core` / `combase.dll` / Win8+ API，仅用 `windows-sys 0.60` `kernel32.dll`。

use crate::host::CoreHost;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;
use tokio::time::Duration;
use walkdir::WalkDir;

pub const EV_PROGRESS: &str = "update:progress";
/// 新版本已暂存并校验就绪，前端据此显示更新角标。
pub const EV_AVAILABLE: &str = "update:available";
/// 新版本已暂存就绪且当前空闲（无运行中会话），前端据此弹出更新确认框（每个 buildId 每次运行仅一次）。
pub const EV_PROMPT: &str = "update:prompt";

const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_PATCH_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ZIP_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;

/// 后台定时下载与手动检查/应用串行执行，避免暂存目录并发覆盖。
static UPDATE_OPERATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// 最近一次在线检查发现的最新 `buildId`，阻止已下载的旧版中间暂存包被提示或应用。
static LATEST_DISCOVERED_BUILD: RwLock<Option<String>> = RwLock::new(None);

fn github_repo() -> &'static str {
    option_env!("NOVA_GH_REPO").unwrap_or("llyb120/nova-lite")
}

fn compiled_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn compiled_build_sha() -> &'static str {
    option_env!("NOVA_BUILD_SHA").unwrap_or("dev")
}

fn short_sha(sha: &str) -> Option<String> {
    let trimmed = sha.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("dev") {
        return None;
    }
    Some(trimmed.chars().take(7).collect())
}

fn current_display_version() -> String {
    match short_sha(compiled_build_sha()) {
        Some(short) => format!("{}+{short}", compiled_version()),
        None => compiled_version().to_string(),
    }
}

fn manifest_url() -> String {
    if let Ok(override_url) = std::env::var("NOVA_UPDATE_MANIFEST_URL") {
        let trimmed = override_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    format!(
        "https://github.com/{}/releases/latest/download/update-manifest.json",
        github_repo()
    )
}

fn remember_latest_discovered(build_id: &str) {
    if build_id.trim().is_empty() {
        return;
    }
    if let Ok(mut guard) = LATEST_DISCOVERED_BUILD.write() {
        *guard = Some(build_id.to_string());
    }
}

fn latest_discovered_build() -> Option<String> {
    LATEST_DISCOVERED_BUILD
        .read()
        .ok()
        .and_then(|g| g.clone())
}

fn staged_is_latest_discovered(staged_build_id: &str, latest: Option<&str>) -> bool {
    latest.map(|id| id == staged_build_id).unwrap_or(true)
}

// ---------------------------------------------------------------------------
// Manifest & Plan Data Structures
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentArtifact {
    pub sha256: String,
    pub size: u64,
    pub asset: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestComponents {
    pub exe: ComponentArtifact,
    pub ui: ComponentArtifact,
    pub ext: ComponentArtifact,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeltaArtifact {
    pub component: String,
    pub from_sha256: String,
    pub to_sha256: String,
    pub patch_sha256: String,
    pub size: u64,
    pub asset: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateManifest {
    pub schema_version: u32,
    pub version: String,
    pub build_id: String,
    #[serde(default)]
    pub commit_sha: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub release_tag: String,
    #[serde(default)]
    pub release_notes: String,
    pub components: ManifestComponents,
    #[serde(default)]
    pub deltas: Vec<DeltaArtifact>,
}

impl UpdateManifest {
    fn display_latest(&self) -> String {
        let cur_ver = compiled_version();
        if self.release_tag.starts_with('v') && !self.version.is_empty() && self.version != cur_ver {
            self.version.clone()
        } else if !self.build_id.is_empty() {
            self.build_id.clone()
        } else {
            self.version.clone()
        }
    }
}

#[derive(Debug, Clone)]
struct LocalInstallSnapshot {
    app_dir: PathBuf,
    exe_path: PathBuf,
    exe_sha256: String,
    ui_sha256: Option<String>,
    ext_sha256: Option<String>,
}

#[derive(Debug, Clone)]
struct UpdatePlan {
    exe_changed: bool,
    ui_changed: bool,
    ext_changed: bool,
    has_update: bool,
    delta: Option<DeltaArtifact>,
    ui_only: bool,
    is_delta: bool,
    download_bytes: u64,
    changed_components: Vec<String>,
}

impl UpdatePlan {
    fn compute(local: &LocalInstallSnapshot, manifest: &UpdateManifest) -> Self {
        let exe_changed = !local.exe_sha256.eq_ignore_ascii_case(&manifest.components.exe.sha256);
        let ui_changed = local
            .ui_sha256
            .as_deref()
            .map(|h| !h.eq_ignore_ascii_case(&manifest.components.ui.sha256))
            .unwrap_or(true);
        let ext_changed = local
            .ext_sha256
            .as_deref()
            .map(|h| !h.eq_ignore_ascii_case(&manifest.components.ext.sha256))
            .unwrap_or(true);
        let has_update = exe_changed || ui_changed || ext_changed;

        let delta = if exe_changed {
            manifest
                .deltas
                .iter()
                .find(|d| {
                    d.component == "exe"
                        && d.from_sha256.eq_ignore_ascii_case(&local.exe_sha256)
                        && d.to_sha256.eq_ignore_ascii_case(&manifest.components.exe.sha256)
                        && !d.url.trim().is_empty()
                        && !d.patch_sha256.trim().is_empty()
                })
                .cloned()
        } else {
            None
        };

        let is_delta = exe_changed && delta.is_some();
        let ui_only = has_update && !exe_changed;

        let mut changed_components = Vec::new();
        let mut download_bytes = 0u64;
        if exe_changed {
            changed_components.push("exe".into());
            download_bytes = download_bytes.saturating_add(
                delta
                    .as_ref()
                    .map(|d| d.size)
                    .unwrap_or(manifest.components.exe.size),
            );
        }
        if ui_changed {
            changed_components.push("ui".into());
            download_bytes = download_bytes.saturating_add(manifest.components.ui.size);
        }
        if ext_changed {
            changed_components.push("ext".into());
            download_bytes = download_bytes.saturating_add(manifest.components.ext.size);
        }

        Self {
            exe_changed,
            ui_changed,
            ext_changed,
            has_update,
            delta,
            ui_only,
            is_delta,
            download_bytes,
            changed_components,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StagedMarker {
    version: String,
    build_id: String,
    #[serde(default)]
    commit_sha: String,
    #[serde(default)]
    release_tag: String,
    #[serde(default)]
    release_notes: String,
    #[serde(default)]
    published_at: String,
    staging_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exe_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ui_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ext_sha256: Option<String>,
    #[serde(default)]
    download_bytes: u64,
    #[serde(default)]
    is_delta: bool,
    #[serde(default)]
    ui_only: bool,
    #[serde(default)]
    changed_components: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct RestoreMarker {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
}

/// 供 `main.rs` `--apply-update` CLI 子模式传入的参数。
#[derive(Debug, Clone)]
pub struct ApplyUpdateArgs {
    pub target_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub parent_pid: u32,
    pub relaunch: bool,
}

// ---------------------------------------------------------------------------
// Deterministic Hashing (Aligned Byte-for-Byte with scripts/package_win7.py)
// ---------------------------------------------------------------------------

pub fn bytes_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("读取文件哈希失败（{}）：{e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件失败（{}）：{e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 确定性目录树哈希（与 `scripts/package_win7.py` 逐字节一致）：
/// 递归收集全部普通文件，相对路径使用 `/` 分隔并按 UTF-8 字节序升序排列，
/// 对每个文件向 SHA-256 依次喂入 `<rel_path>\0<len_u64_be><file_bytes>`。
pub fn tree_sha256(dir: &Path) -> Result<String, String> {
    if !dir.is_dir() {
        return Err(format!("目录不存在：{}", dir.display()));
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(dir).follow_links(false) {
        let entry = entry.map_err(|e| format!("遍历目录失败（{}）：{e}", dir.display()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(dir)
            .map_err(|e| format!("计算相对路径失败：{e}"))?;
        let rel_posix = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        if rel_posix.is_empty() {
            continue;
        }
        files.push((rel_posix, entry.into_path()));
    }
    files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    for (rel_posix, path) in files {
        let meta = std::fs::metadata(&path)
            .map_err(|e| format!("读取文件元数据失败（{}）：{e}", path.display()))?;
        let expected_len = meta.len();
        hasher.update(rel_posix.as_bytes());
        hasher.update([0u8]);
        hasher.update(expected_len.to_be_bytes());
        let mut file = std::fs::File::open(&path)
            .map_err(|e| format!("打开文件失败（{}）：{e}", path.display()))?;
        let mut read_total = 0u64;
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("读取文件失败（{}）：{e}", path.display()))?;
            if n == 0 {
                break;
            }
            read_total += n as u64;
            hasher.update(&buf[..n]);
        }
        if read_total != expected_len {
            return Err(format!(
                "文件大小在哈希计算期间变化（{}）：{read_total}/{expected_len}",
                path.display()
            ));
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

// ---------------------------------------------------------------------------
// Pure-Rust Binary Delta (bidiff + bipatch + bzip2/libbz2-rs-sys)
// ---------------------------------------------------------------------------

/// 生成 `old_path -> new_path` 的纯 Rust 二进制差分补丁，并执行内存回环 SHA-256 自检。
pub fn make_delta_file(old_path: &Path, new_path: &Path, patch_path: &Path) -> Result<(), String> {
    let old_bytes = std::fs::read(old_path)
        .map_err(|e| format!("读取旧版文件失败（{}）：{e}", old_path.display()))?;
    let new_bytes = std::fs::read(new_path)
        .map_err(|e| format!("读取新版文件失败（{}）：{e}", new_path.display()))?;
    let new_sha = bytes_sha256(&new_bytes);

    let mut patch_bytes = Vec::new();
    {
        let mut encoder =
            bzip2::write::BzEncoder::new(&mut patch_bytes, bzip2::Compression::best());
        bidiff::simple_diff(&old_bytes, &new_bytes, &mut encoder)
            .map_err(|e| format!("生成二进制差分补丁失败：{e}"))?;
        encoder
            .finish()
            .map_err(|e| format!("压缩二进制差分补丁失败：{e}"))?;
    }

    // 内存回环校验：确保 CI 绝不会发布无法还原出目标 SHA-256 的损坏补丁。
    let reconstructed = apply_delta_bytes(&old_bytes, &patch_bytes)?;
    let got_sha = bytes_sha256(&reconstructed);
    if !got_sha.eq_ignore_ascii_case(&new_sha) {
        return Err(format!(
            "差分补丁回环校验失败：预期 {new_sha}，实际 {got_sha}"
        ));
    }

    if let Some(parent) = patch_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建补丁输出目录失败（{}）：{e}", parent.display()))?;
        }
    }
    let tmp = patch_path.with_extension("patch.tmp");
    std::fs::write(&tmp, &patch_bytes)
        .map_err(|e| format!("写入临时补丁文件失败（{}）：{e}", tmp.display()))?;
    if patch_path.exists() {
        let _ = std::fs::remove_file(patch_path);
    }
    std::fs::rename(&tmp, patch_path)
        .map_err(|e| format!("落盘补丁文件失败（{}）：{e}", patch_path.display()))?;
    Ok(())
}

fn apply_delta_bytes(old_bytes: &[u8], patch_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let decoder = bzip2::read::BzDecoder::new(Cursor::new(patch_bytes));
    let reader = bipatch::Reader::new(decoder, Cursor::new(old_bytes))
        .map_err(|e| format!("解析差分补丁头失败：{e}"))?;
    let mut bounded = reader.take(MAX_PATCH_OUTPUT_BYTES + 1);
    let mut output = Vec::new();
    bounded
        .read_to_end(&mut output)
        .map_err(|e| format!("应用差分补丁失败：{e}"))?;
    if output.len() as u64 > MAX_PATCH_OUTPUT_BYTES {
        return Err("差分合成结果超过体积上限".into());
    }
    Ok(output)
}

/// 将 `patch_path` 应用于 `old_path` 合成到 `out_path`，并严格校验输出 SHA-256。
pub fn apply_delta_file(
    old_path: &Path,
    patch_path: &Path,
    out_path: &Path,
    expected_sha256: &str,
) -> Result<(), String> {
    let old_bytes = std::fs::read(old_path)
        .map_err(|e| format!("读取本地基准文件失败（{}）：{e}", old_path.display()))?;
    let patch_bytes = std::fs::read(patch_path)
        .map_err(|e| format!("读取差分补丁失败（{}）：{e}", patch_path.display()))?;
    let output = apply_delta_bytes(&old_bytes, &patch_bytes)?;
    let actual_sha = bytes_sha256(&output);
    if !actual_sha.eq_ignore_ascii_case(expected_sha256.trim()) {
        return Err(format!(
            "差分合成文件 SHA-256 校验失败：预期 {expected_sha256}，实际 {actual_sha}"
        ));
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目标目录失败（{}）：{e}", parent.display()))?;
        }
    }
    let tmp = out_path.with_extension("delta.tmp");
    std::fs::write(&tmp, &output)
        .map_err(|e| format!("写入合成文件失败（{}）：{e}", tmp.display()))?;
    if out_path.exists() {
        let _ = std::fs::remove_file(out_path);
    }
    std::fs::rename(&tmp, out_path)
        .map_err(|e| format!("落盘合成文件失败（{}）：{e}", out_path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// PE Image Validation & Safe ZIP Extraction
// ---------------------------------------------------------------------------

#[cfg(any(windows, test))]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[cfg(any(windows, test))]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(any(windows, test))]
fn expected_pe_machine() -> Option<u16> {
    #[cfg(target_arch = "x86_64")]
    {
        Some(0x8664)
    }
    #[cfg(target_arch = "x86")]
    {
        Some(0x014c)
    }
    #[cfg(target_arch = "aarch64")]
    {
        Some(0xaa64)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")))]
    {
        None
    }
}

#[cfg(any(windows, test))]
fn validate_pe_image(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 0x40 {
        return Err("文件太小".into());
    }
    if bytes.get(0..2) != Some(b"MZ") {
        return Err("缺少 MZ 文件头".into());
    }
    let pe_offset = read_u32(bytes, 0x3c).ok_or("缺少 PE 偏移")? as usize;
    let coff_end = pe_offset.checked_add(24).ok_or("PE 头偏移溢出")?;
    if coff_end > bytes.len() {
        return Err("PE 头不完整".into());
    }
    if bytes.get(pe_offset..pe_offset + 4) != Some(b"PE\0\0") {
        return Err("缺少 PE 文件头".into());
    }
    let machine = read_u16(bytes, pe_offset + 4).ok_or("缺少架构字段")?;
    if let Some(expected) = expected_pe_machine() {
        if machine != expected {
            return Err(format!("架构不匹配：0x{machine:04x} != 0x{expected:04x}"));
        }
    }
    let section_count = read_u16(bytes, pe_offset + 6).ok_or("缺少节数量")? as usize;
    if section_count == 0 {
        return Err("没有 PE 节".into());
    }
    let optional_header_size = read_u16(bytes, pe_offset + 20).ok_or("缺少可选头长度")? as usize;
    let optional_header_start = pe_offset + 24;
    let optional_header_end = optional_header_start
        .checked_add(optional_header_size)
        .ok_or("可选头长度溢出")?;
    if optional_header_end > bytes.len() {
        return Err("可选头不完整".into());
    }
    let magic = read_u16(bytes, optional_header_start).ok_or("缺少可选头标记")?;
    if magic != 0x010b && magic != 0x020b {
        return Err("可选头标记无效".into());
    }
    let section_table_end = optional_header_end
        .checked_add(section_count.checked_mul(40).ok_or("节表长度溢出")?)
        .ok_or("节表长度溢出")?;
    if section_table_end > bytes.len() {
        return Err("节表不完整".into());
    }
    for i in 0..section_count {
        let offset = optional_header_end + i * 40;
        let raw_size = read_u32(bytes, offset + 16).ok_or("缺少节大小")? as usize;
        let raw_ptr = read_u32(bytes, offset + 20).ok_or("缺少节偏移")? as usize;
        if raw_size == 0 {
            continue;
        }
        let raw_end = raw_ptr.checked_add(raw_size).ok_or("节范围溢出")?;
        if raw_ptr == 0 || raw_end > bytes.len() {
            return Err(format!("文件被截断：{raw_end} > {}", bytes.len()));
        }
    }
    Ok(())
}

fn validate_staged_exe(path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取新版可执行文件失败：{e}"))?;
    #[cfg(windows)]
    {
        validate_pe_image(&bytes).map_err(|e| format!("新版可执行文件校验失败：{e}"))
    }
    #[cfg(not(windows))]
    {
        if bytes.is_empty() {
            return Err("新版可执行文件为空".into());
        }
        Ok(())
    }
}

fn safe_relative_zip_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains('\\') || raw.contains('\0') {
        return Err(format!("不安全的 ZIP 路径：{raw:?}"));
    }
    let mut out = PathBuf::new();
    for segment in raw.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." || segment.contains(':') {
            return Err(format!("不安全的 ZIP 路径段：{raw:?}"));
        }
        out.push(segment);
    }
    Ok(out)
}

fn extract_zip_safely(zip_bytes: &[u8], dest_dir: &Path) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| format!("更新包 ZIP 损坏：{e}"))?;
    let mut total_written = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取 ZIP 条目失败：{e}"))?;
        let raw_name = entry
            .name()
            .map_err(|e| format!("读取 ZIP 条目名失败：{e}"))?;
        let rel = safe_relative_zip_path(&raw_name)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(&rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("创建解压目录失败（{}）：{e}", target.display()))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建解压父目录失败（{}）：{e}", parent.display()))?;
        }
        let mut out = std::fs::File::create(&target)
            .map_err(|e| format!("创建解压文件失败（{}）：{e}", target.display()))?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("解压文件失败（{}）：{e}", rel.display()))?;
            if n == 0 {
                break;
            }
            total_written = total_written.saturating_add(n as u64);
            if total_written > MAX_ZIP_EXPANDED_BYTES {
                return Err("更新包解压体积超过安全上限".into());
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("写入解压文件失败（{}）：{e}", target.display()))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Local Install Inspection & Marker Helpers
// ---------------------------------------------------------------------------

fn detect_local_install() -> Result<LocalInstallSnapshot, String> {
    let exe_path = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    let app_dir = exe_path
        .parent()
        .ok_or("无法确定安装目录")?
        .to_path_buf();
    let exe_sha256 = file_sha256(&exe_path)?;
    let ui_dir = app_dir.join("ui");
    let ui_sha256 = if ui_dir.join("index.html").is_file() {
        tree_sha256(&ui_dir).ok()
    } else {
        None
    };
    let ext_dir = app_dir.join("extensions").join("nova-chrome");
    let ext_sha256 = if ext_dir.join("manifest.json").is_file() {
        tree_sha256(&ext_dir).ok()
    } else {
        None
    };
    Ok(LocalInstallSnapshot {
        app_dir,
        exe_path,
        exe_sha256,
        ui_sha256,
        ext_sha256,
    })
}

fn marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join("update-staged.json")
}

fn restore_path(data_dir: &Path) -> PathBuf {
    data_dir.join("update-restore.json")
}

fn staging_root(data_dir: &Path) -> PathBuf {
    data_dir.join("updates").join("staging")
}

fn safe_dir_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "staged".into()
    } else {
        cleaned
    }
}

fn read_marker(data_dir: &Path) -> Option<StagedMarker> {
    let text = std::fs::read_to_string(marker_path(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_marker(data_dir: &Path, marker: &StagedMarker) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
    let path = marker_path(data_dir);
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(marker).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, json).map_err(|e| format!("写入更新标记失败：{e}"))?;
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("落盘更新标记失败：{e}"))?;
    Ok(())
}

fn clear_marker_and_staging(data_dir: &Path, staging_dir: Option<&Path>) {
    let _ = std::fs::remove_file(marker_path(data_dir));
    if let Some(dir) = staging_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn valid_staged(data_dir: &Path, local: &LocalInstallSnapshot) -> Option<StagedMarker> {
    let marker = read_marker(data_dir)?;
    let dir = PathBuf::from(&marker.staging_dir);
    if !dir.is_dir() {
        clear_marker_and_staging(data_dir, None);
        return None;
    }

    // 检查是否至少有一项暂存组件仍与当前安装版本不同；若用户已运行该版本则自动清理陈旧暂存。
    let mut still_needed = false;
    if let Some(ref want_exe) = marker.exe_sha256 {
        let staged_exe = dir.join("nova-lite.exe");
        let ok = staged_exe.is_file()
            && validate_staged_exe(&staged_exe).is_ok()
            && file_sha256(&staged_exe)
                .map(|h| h.eq_ignore_ascii_case(want_exe))
                .unwrap_or(false);
        if !ok {
            clear_marker_and_staging(data_dir, Some(&dir));
            return None;
        }
        if !local.exe_sha256.eq_ignore_ascii_case(want_exe) {
            still_needed = true;
        }
    }
    if let Some(ref want_ui) = marker.ui_sha256 {
        let staged_ui = dir.join("ui");
        let ok = staged_ui.join("index.html").is_file()
            && tree_sha256(&staged_ui)
                .map(|h| h.eq_ignore_ascii_case(want_ui))
                .unwrap_or(false);
        if !ok {
            clear_marker_and_staging(data_dir, Some(&dir));
            return None;
        }
        if local
            .ui_sha256
            .as_deref()
            .map(|h| !h.eq_ignore_ascii_case(want_ui))
            .unwrap_or(true)
        {
            still_needed = true;
        }
    }
    if let Some(ref want_ext) = marker.ext_sha256 {
        let staged_ext = dir.join("extensions").join("nova-chrome");
        let ok = staged_ext.join("manifest.json").is_file()
            && tree_sha256(&staged_ext)
                .map(|h| h.eq_ignore_ascii_case(want_ext))
                .unwrap_or(false);
        if !ok {
            clear_marker_and_staging(data_dir, Some(&dir));
            return None;
        }
        if local
            .ext_sha256
            .as_deref()
            .map(|h| !h.eq_ignore_ascii_case(want_ext))
            .unwrap_or(true)
        {
            still_needed = true;
        }
    }

    if !still_needed {
        clear_marker_and_staging(data_dir, Some(&dir));
        return None;
    }
    Some(marker)
}

fn staged_matches_plan(marker: &StagedMarker, manifest: &UpdateManifest, plan: &UpdatePlan) -> bool {
    if marker.build_id != manifest.build_id {
        return false;
    }
    let exe_ok = if plan.exe_changed {
        marker
            .exe_sha256
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(&manifest.components.exe.sha256))
    } else {
        marker.exe_sha256.is_none()
    };
    let ui_ok = if plan.ui_changed {
        marker
            .ui_sha256
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(&manifest.components.ui.sha256))
    } else {
        marker.ui_sha256.is_none()
    };
    let ext_ok = if plan.ext_changed {
        marker
            .ext_sha256
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(&manifest.components.ext.sha256))
    } else {
        marker.ext_sha256.is_none()
    };
    exe_ok && ui_ok && ext_ok
}

fn write_restore_thread(data_dir: &Path, thread_id: Option<&str>) {
    let path = restore_path(data_dir);
    let marker = RestoreMarker {
        thread_id: thread_id.map(str::to_string),
    };
    let _ = std::fs::create_dir_all(data_dir);
    if let Ok(text) = serde_json::to_string_pretty(&marker) {
        let _ = std::fs::write(path, text);
    }
}

/// 读取并清除升级重启前的会话 ID。
pub fn take_restore_thread(host: &CoreHost) -> Option<String> {
    let path = restore_path(&host.state().config_dir);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_str::<RestoreMarker>(&text)
        .ok()
        .and_then(|m| m.thread_id)
}

// ---------------------------------------------------------------------------
// HTTP Helpers (Win7-safe winreg proxy + 403 no-proxy fallback)
// ---------------------------------------------------------------------------

fn build_http_client(
    request_timeout: Option<Duration>,
    use_proxy: bool,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .user_agent(format!("NovaLite/{}", compiled_version()));
    if use_proxy {
        builder = crate::path_env::apply_windows_system_proxy(builder);
    } else {
        builder = builder.no_proxy();
    }
    if let Some(t) = request_timeout {
        builder = builder.timeout(t);
    }
    builder.build().map_err(|e| e.to_string())
}

fn should_retry_without_proxy(status: reqwest::StatusCode, proxy_configured: bool) -> bool {
    status == reqwest::StatusCode::FORBIDDEN && proxy_configured
}

async fn get_with_proxy_fallback(
    url: &str,
    request_timeout: Option<Duration>,
) -> Result<reqwest::Response, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("无效的更新地址：{e}"))?;
    let proxy_configured = crate::path_env::http_proxy_for_url(&parsed).is_some();
    let client = build_http_client(request_timeout, true)?;
    let mut resp = client
        .get(parsed.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if should_retry_without_proxy(resp.status(), proxy_configured) {
        let direct = build_http_client(request_timeout, false)?;
        resp = direct.get(parsed).send().await.map_err(|e| e.to_string())?;
    }
    Ok(resp)
}

async fn fetch_manifest(url: &str) -> Result<Option<UpdateManifest>, String> {
    let resp = get_with_proxy_fallback(url, Some(Duration::from_secs(20)))
        .await
        .map_err(|e| format!("检查更新失败：{e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("检查更新失败：HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读取更新清单失败：{e}"))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("更新清单体积超过限制".into());
    }
    let manifest: UpdateManifest =
        serde_json::from_slice(&bytes).map_err(|e| format!("解析更新清单失败：{e}"))?;
    if manifest.schema_version != 1 {
        return Err(format!("不支持的更新清单版本：{}", manifest.schema_version));
    }
    if manifest.build_id.trim().is_empty() || manifest.components.exe.sha256.trim().is_empty() {
        return Err("更新清单缺少必要字段".into());
    }
    Ok(Some(manifest))
}

async fn download_bytes_with_progress<F>(
    url: &str,
    base_downloaded: u64,
    grand_total: u64,
    mut on_progress: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(u64, u64),
{
    let resp = get_with_proxy_fallback(url, None)
        .await
        .map_err(|e| format!("下载更新失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载更新失败：HTTP {}", resp.status()));
    }
    let content_len = resp.content_length().unwrap_or(0);
    let effective_total = grand_total.max(base_downloaded.saturating_add(content_len));
    let mut out = Vec::with_capacity(content_len.min(32 * 1024 * 1024) as usize);
    let mut stream = resp.bytes_stream();
    let mut last_emit = std::time::Instant::now();
    on_progress(base_downloaded, effective_total);
    while let Some(item) = stream.next().await {
        let chunk = item.map_err(|e| format!("下载中断：{e}"))?;
        out.extend_from_slice(&chunk);
        if out.len() as u64 > MAX_ZIP_EXPANDED_BYTES {
            return Err("下载文件超过安全体积上限".into());
        }
        let current = base_downloaded.saturating_add(out.len() as u64);
        if last_emit.elapsed().as_millis() >= 80 {
            on_progress(current, effective_total.max(current));
            last_emit = std::time::Instant::now();
        }
    }
    let final_dl = base_downloaded.saturating_add(out.len() as u64);
    on_progress(final_dl, effective_total.max(final_dl));
    Ok(out)
}

// ---------------------------------------------------------------------------
// Public RPC / Runtime API
// ---------------------------------------------------------------------------

fn build_update_info_json(
    manifest: Option<&UpdateManifest>,
    plan: Option<&UpdatePlan>,
    staged: Option<&StagedMarker>,
) -> Value {
    let current = current_display_version();
    let current_ver = compiled_version();
    let cur_sha = short_sha(compiled_build_sha());

    if let (Some(m), Some(p)) = (manifest, plan) {
        let is_staged = p.has_update
            && staged.is_some_and(|s| staged_matches_plan(s, m, p))
            && staged_is_latest_discovered(&m.build_id, latest_discovered_build().as_deref());
        let effective_bytes = if is_staged {
            staged.map(|s| s.download_bytes).unwrap_or(p.download_bytes)
        } else {
            p.download_bytes
        };
        let effective_delta = if is_staged {
            staged.map(|s| s.is_delta).unwrap_or(p.is_delta)
        } else {
            p.is_delta
        };
        return json!({
            "current": current,
            "currentVersion": current_ver,
            "currentSha": cur_sha,
            "latest": m.display_latest(),
            "buildId": m.build_id,
            "releaseTag": m.release_tag,
            "releaseNotes": m.release_notes,
            "publishedAt": m.published_at,
            "hasUpdate": p.has_update,
            "staged": is_staged,
            "size": effective_bytes,
            "downloadBytes": effective_bytes,
            "isDelta": effective_delta,
            "uiOnly": p.ui_only,
            "changedComponents": p.changed_components,
            "downloadUrl": m.components.exe.url,
        });
    }

    if let Some(s) = staged {
        if staged_is_latest_discovered(&s.build_id, latest_discovered_build().as_deref()) {
            let latest = if s.release_tag.starts_with('v')
                && !s.version.is_empty()
                && s.version != current_ver
            {
                s.version.clone()
            } else if !s.build_id.is_empty() {
                s.build_id.clone()
            } else {
                s.version.clone()
            };
            return json!({
                "current": current,
                "currentVersion": current_ver,
                "currentSha": cur_sha,
                "latest": latest,
                "buildId": s.build_id,
                "releaseTag": s.release_tag,
                "releaseNotes": s.release_notes,
                "publishedAt": s.published_at,
                "hasUpdate": true,
                "staged": true,
                "size": s.download_bytes,
                "downloadBytes": s.download_bytes,
                "isDelta": s.is_delta,
                "uiOnly": s.ui_only,
                "changedComponents": s.changed_components,
            });
        }
    }

    json!({
        "current": current,
        "currentVersion": current_ver,
        "currentSha": cur_sha,
        "hasUpdate": false,
        "staged": false,
    })
}

/// 本地零联网读取当前版本与已暂存更新状态（供前端启动即反映角标）。
pub fn get_status(host: &CoreHost) -> Value {
    let data_dir = host.state().config_dir.clone();
    let staged = detect_local_install()
        .ok()
        .and_then(|local| valid_staged(&data_dir, &local));
    build_update_info_json(None, None, staged.as_ref())
}

/// 本地判断：是否存在已暂存且仍为最新发现版本的更新 `buildId`（零联网，供空闲弹窗定时器使用）。
pub fn staged_upgrade_build_id(host: &CoreHost) -> Option<String> {
    let data_dir = host.state().config_dir.clone();
    let local = detect_local_install().ok()?;
    let marker = valid_staged(&data_dir, &local)?;
    if !staged_is_latest_discovered(&marker.build_id, latest_discovered_build().as_deref()) {
        return None;
    }
    Some(marker.build_id)
}

async fn check_with_install(
    data_dir: &Path,
    local: &LocalInstallSnapshot,
    url: &str,
) -> Result<(Value, Option<UpdateManifest>, Option<UpdatePlan>), String> {
    let Some(manifest) = fetch_manifest(url).await? else {
        return Ok((build_update_info_json(None, None, None), None, None));
    };
    remember_latest_discovered(&manifest.build_id);
    let plan = UpdatePlan::compute(local, &manifest);
    let staged = valid_staged(data_dir, local);
    let info = build_update_info_json(Some(&manifest), Some(&plan), staged.as_ref());
    Ok((info, Some(manifest), Some(plan)))
}

/// 在线检查 GitHub `update-manifest.json` 并与本地组件哈希比对。
pub async fn check(host: &CoreHost) -> Result<Value, String> {
    let data_dir = host.state().config_dir.clone();
    let local = tokio::task::spawn_blocking(detect_local_install)
        .await
        .map_err(|e| e.to_string())??;
    let url = manifest_url();
    let (info, _, _) = check_with_install(&data_dir, &local, &url).await?;
    Ok(info)
}

async fn download_and_stage_with_install<F>(
    data_dir: &Path,
    local: &LocalInstallSnapshot,
    url: &str,
    mut emit_progress: F,
) -> Result<Value, String>
where
    F: FnMut(&str, u64, u64, &str, &str, bool, bool),
{
    let (_, manifest, plan) = check_with_install(data_dir, local, url).await?;
    let (Some(manifest), Some(plan)) = (manifest, plan) else {
        return Ok(json!({ "ready": false, "hasUpdate": false }));
    };
    if !plan.has_update {
        return Ok(json!({ "ready": false, "hasUpdate": false }));
    }

    let display_ver = manifest.display_latest();
    if let Some(existing) = valid_staged(data_dir, local) {
        if staged_matches_plan(&existing, &manifest, &plan) {
            return Ok(json!({
                "ready": true,
                "hasUpdate": true,
                "version": display_ver,
                "buildId": manifest.build_id,
                "downloadBytes": existing.download_bytes,
                "isDelta": existing.is_delta,
                "uiOnly": existing.ui_only,
                "changedComponents": existing.changed_components,
            }));
        }
    }

    let stage_dir = staging_root(data_dir).join(safe_dir_segment(&manifest.build_id));
    let _ = std::fs::remove_dir_all(&stage_dir);
    std::fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("创建更新暂存目录失败（{}）：{e}", stage_dir.display()))?;

    let grand_total = plan.download_bytes;
    let mut downloaded_so_far = 0u64;
    let mut used_delta = false;
    let mut actual_download_bytes = 0u64;

    let stage_result: Result<(), String> = async {
        // 1. `exe` 组件：优先差分补丁，失败无缝回退完整 `nova-lite-exe.zip`
        if plan.exe_changed {
            let staged_exe = stage_dir.join("nova-lite.exe");
            let mut exe_ready = false;

            if let Some(ref delta) = plan.delta {
                let delta_attempt: Result<u64, String> = async {
                    let patch_bytes = download_bytes_with_progress(
                        &delta.url,
                        downloaded_so_far,
                        grand_total,
                        |dl, tot| {
                            emit_progress(
                                "downloading",
                                dl,
                                tot,
                                &display_ver,
                                &manifest.build_id,
                                true,
                                false,
                            );
                        },
                    )
                    .await?;
                    let patch_len = patch_bytes.len() as u64;
                    let patch_sha = bytes_sha256(&patch_bytes);
                    if !patch_sha.eq_ignore_ascii_case(&delta.patch_sha256) {
                        return Err(format!(
                            "差分补丁 SHA-256 不匹配：预期 {}，实际 {patch_sha}",
                            delta.patch_sha256
                        ));
                    }
                    let patch_path = stage_dir.join("delta.patch");
                    std::fs::write(&patch_path, &patch_bytes)
                        .map_err(|e| format!("写入差分补丁失败：{e}"))?;

                    emit_progress(
                        "patching",
                        downloaded_so_far + patch_len,
                        grand_total.max(downloaded_so_far + patch_len),
                        &display_ver,
                        &manifest.build_id,
                        true,
                        false,
                    );

                    let old_exe = local.exe_path.clone();
                    let patch_p = patch_path.clone();
                    let out_exe = staged_exe.clone();
                    let want_sha = manifest.components.exe.sha256.clone();
                    tokio::task::spawn_blocking(move || -> Result<(), String> {
                        apply_delta_file(&old_exe, &patch_p, &out_exe, &want_sha)?;
                        validate_staged_exe(&out_exe)?;
                        Ok(())
                    })
                    .await
                    .map_err(|e| e.to_string())??;
                    let _ = std::fs::remove_file(&patch_path);
                    Ok(patch_len)
                }
                .await;

                match delta_attempt {
                    Ok(patch_len) => {
                        downloaded_so_far = downloaded_so_far.saturating_add(patch_len);
                        actual_download_bytes = actual_download_bytes.saturating_add(patch_len);
                        used_delta = true;
                        exe_ready = true;
                    }
                    Err(err) => {
                        eprintln!("[updater] 差分补丁失败，自动回退下载完整 exe 组件：{err}");
                        let _ = std::fs::remove_file(&staged_exe);
                        let _ = std::fs::remove_file(stage_dir.join("delta.patch"));
                    }
                }
            }

            if !exe_ready {
                let fallback_total = downloaded_so_far
                    .saturating_add(manifest.components.exe.size)
                    .saturating_add(if plan.ui_changed { manifest.components.ui.size } else { 0 })
                    .saturating_add(if plan.ext_changed { manifest.components.ext.size } else { 0 });
                let zip_bytes = download_bytes_with_progress(
                    &manifest.components.exe.url,
                    downloaded_so_far,
                    fallback_total,
                    |dl, tot| {
                        emit_progress(
                            "downloading",
                            dl,
                            tot,
                            &display_ver,
                            &manifest.build_id,
                            false,
                            false,
                        );
                    },
                )
                .await?;
                let zip_len = zip_bytes.len() as u64;
                downloaded_so_far = downloaded_so_far.saturating_add(zip_len);
                actual_download_bytes = actual_download_bytes.saturating_add(zip_len);

                emit_progress(
                    "extracting",
                    downloaded_so_far,
                    fallback_total.max(downloaded_so_far),
                    &display_ver,
                    &manifest.build_id,
                    false,
                    false,
                );
                let dir_clone = stage_dir.clone();
                let want_sha = manifest.components.exe.sha256.clone();
                tokio::task::spawn_blocking(move || -> Result<(), String> {
                    extract_zip_safely(&zip_bytes, &dir_clone)?;
                    let exe = dir_clone.join("nova-lite.exe");
                    if !exe.is_file() {
                        return Err("nova-lite-exe.zip 缺少 nova-lite.exe".into());
                    }
                    validate_staged_exe(&exe)?;
                    let got_sha = file_sha256(&exe)?;
                    if !got_sha.eq_ignore_ascii_case(&want_sha) {
                        return Err(format!(
                            "nova-lite.exe SHA-256 校验失败：预期 {want_sha}，实际 {got_sha}"
                        ));
                    }
                    Ok(())
                })
                .await
                .map_err(|e| e.to_string())??;
            }
        }

        // 2. `ui` 组件
        if plan.ui_changed {
            let zip_bytes = download_bytes_with_progress(
                &manifest.components.ui.url,
                downloaded_so_far,
                grand_total.max(downloaded_so_far),
                |dl, tot| {
                    emit_progress(
                        "downloading",
                        dl,
                        tot,
                        &display_ver,
                        &manifest.build_id,
                        used_delta,
                        plan.ui_only,
                    );
                },
            )
            .await?;
            let zip_len = zip_bytes.len() as u64;
            downloaded_so_far = downloaded_so_far.saturating_add(zip_len);
            actual_download_bytes = actual_download_bytes.saturating_add(zip_len);
            emit_progress(
                "extracting",
                downloaded_so_far,
                grand_total.max(downloaded_so_far),
                &display_ver,
                &manifest.build_id,
                used_delta,
                plan.ui_only,
            );
            let dir_clone = stage_dir.clone();
            let want_sha = manifest.components.ui.sha256.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                extract_zip_safely(&zip_bytes, &dir_clone)?;
                let ui_dir = dir_clone.join("ui");
                if !ui_dir.join("index.html").is_file() {
                    return Err("nova-lite-ui.zip 缺少 ui/index.html".into());
                }
                let got_sha = tree_sha256(&ui_dir)?;
                if !got_sha.eq_ignore_ascii_case(&want_sha) {
                    return Err(format!(
                        "ui 目录树哈希校验失败：预期 {want_sha}，实际 {got_sha}"
                    ));
                }
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())??;
        }

        // 3. `ext` 组件
        if plan.ext_changed {
            let zip_bytes = download_bytes_with_progress(
                &manifest.components.ext.url,
                downloaded_so_far,
                grand_total.max(downloaded_so_far),
                |dl, tot| {
                    emit_progress(
                        "downloading",
                        dl,
                        tot,
                        &display_ver,
                        &manifest.build_id,
                        used_delta,
                        plan.ui_only,
                    );
                },
            )
            .await?;
            let zip_len = zip_bytes.len() as u64;
            downloaded_so_far = downloaded_so_far.saturating_add(zip_len);
            actual_download_bytes = actual_download_bytes.saturating_add(zip_len);
            emit_progress(
                "extracting",
                downloaded_so_far,
                grand_total.max(downloaded_so_far),
                &display_ver,
                &manifest.build_id,
                used_delta,
                plan.ui_only,
            );
            let dir_clone = stage_dir.clone();
            let want_sha = manifest.components.ext.sha256.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                extract_zip_safely(&zip_bytes, &dir_clone)?;
                let ext_dir = dir_clone.join("extensions").join("nova-chrome");
                if !ext_dir.join("manifest.json").is_file() {
                    return Err("nova-lite-ext.zip 缺少 extensions/nova-chrome/manifest.json".into());
                }
                let got_sha = tree_sha256(&ext_dir)?;
                if !got_sha.eq_ignore_ascii_case(&want_sha) {
                    return Err(format!(
                        "extensions/nova-chrome 目录树哈希校验失败：预期 {want_sha}，实际 {got_sha}"
                    ));
                }
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())??;
        }

        Ok(())
    }
    .await;

    if let Err(err) = stage_result {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(err);
    }

    // 清理旧的过期暂存目录，仅保留当前最新暂存。
    if let Ok(entries) = std::fs::read_dir(staging_root(data_dir)) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p != stage_dir {
                let _ = std::fs::remove_dir_all(p);
            }
        }
    }

    let marker = StagedMarker {
        version: manifest.version.clone(),
        build_id: manifest.build_id.clone(),
        commit_sha: manifest.commit_sha.clone(),
        release_tag: manifest.release_tag.clone(),
        release_notes: manifest.release_notes.clone(),
        published_at: manifest.published_at.clone(),
        staging_dir: stage_dir.to_string_lossy().into_owned(),
        exe_sha256: plan
            .exe_changed
            .then(|| manifest.components.exe.sha256.clone()),
        ui_sha256: plan
            .ui_changed
            .then(|| manifest.components.ui.sha256.clone()),
        ext_sha256: plan
            .ext_changed
            .then(|| manifest.components.ext.sha256.clone()),
        download_bytes: actual_download_bytes,
        is_delta: used_delta,
        ui_only: plan.ui_only,
        changed_components: plan.changed_components.clone(),
    };
    write_marker(data_dir, &marker)?;

    emit_progress(
        "staged",
        downloaded_so_far,
        downloaded_so_far.max(grand_total),
        &display_ver,
        &manifest.build_id,
        used_delta,
        plan.ui_only,
    );

    Ok(json!({
        "ready": true,
        "hasUpdate": true,
        "version": display_ver,
        "buildId": manifest.build_id,
        "downloadBytes": actual_download_bytes,
        "isDelta": used_delta,
        "uiOnly": plan.ui_only,
        "changedComponents": plan.changed_components,
    }))
}

/// 静默增量下载并暂存最新版本（不替换、不重启）。
pub async fn download_and_stage(host: &CoreHost) -> Result<Value, String> {
    let _guard = UPDATE_OPERATION_LOCK.lock().await;
    let data_dir = host.state().config_dir.clone();
    let local = tokio::task::spawn_blocking(detect_local_install)
        .await
        .map_err(|e| e.to_string())??;
    let url = manifest_url();
    let emit_host = host.clone();
    download_and_stage_with_install(
        &data_dir,
        &local,
        &url,
        move |phase, downloaded, total, version, build_id, is_delta, ui_only| {
            emit_host.emit(
                EV_PROGRESS,
                json!({
                    "phase": phase,
                    "downloaded": downloaded,
                    "total": total,
                    "version": version,
                    "buildId": build_id,
                    "isDelta": is_delta,
                    "uiOnly": ui_only,
                }),
            );
        },
    )
    .await
}

// ---------------------------------------------------------------------------
// Native Win7 Atomic Applier, Rollback & Backup Cleanup
// ---------------------------------------------------------------------------

fn ensure_install_dir_writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".nova-lite-update-write-{}.tmp", std::process::id()));
    std::fs::write(&probe, b"ok")
        .map_err(|e| format!("安装目录无写入权限，请使用管理员权限或移至可写目录后再更新：{e}"))?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

fn remove_path_any(path: &Path) {
    if !path.exists() {
        return;
    }
    if path.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

fn rename_with_retry(from: &Path, to: &Path) -> Result<(), String> {
    let mut last_err = None;
    for attempt in 0..25 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 24 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
            }
        }
    }
    Err(format!(
        "重命名 {} -> {} 失败：{}",
        from.display(),
        to.display(),
        last_err.unwrap()
    ))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("创建目录失败（{}）：{e}", dst.display()))?;
    for entry in WalkDir::new(src).follow_links(false) {
        let entry = entry.map_err(|e| format!("遍历目录失败（{}）：{e}", src.display()))?;
        let rel = entry
            .path()
            .strip_prefix(src)
            .map_err(|e| format!("计算相对路径失败：{e}"))?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("创建目录失败（{}）：{e}", target.display()))?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建父目录失败（{}）：{e}", parent.display()))?;
            }
            std::fs::copy(entry.path(), &target)
                .map_err(|e| format!("复制文件失败（{}）：{e}", target.display()))?;
        }
    }
    Ok(())
}

/// 原子替换目标目录中的 `nova-lite.exe`、`ui/`、`extensions/nova-chrome/`（白名单控制，
/// 绝不触碰 `supermium/` 与 `runtimes/`）。支持跨盘符暂存；任何步骤失败自动全量回滚。
fn apply_staged_directory_swap(target_dir: &Path, staging_dir: &Path) -> Result<(), String> {
    let staged_exe = staging_dir.join("nova-lite.exe");
    let staged_ui = staging_dir.join("ui");
    let staged_ext = staging_dir.join("extensions").join("nova-chrome");

    let has_exe = staged_exe.is_file();
    let has_ui = staged_ui.is_dir();
    let has_ext = staged_ext.is_dir();

    if !has_exe && !has_ui && !has_ext {
        return Err("暂存目录中没有任何可应用的组件".into());
    }
    if has_exe {
        validate_staged_exe(&staged_exe)?;
    }
    if has_ui && !staged_ui.join("index.html").is_file() {
        return Err("暂存 ui 目录缺少 index.html".into());
    }
    if has_ext && !staged_ext.join("manifest.json").is_file() {
        return Err("暂存 extensions/nova-chrome 目录缺少 manifest.json".into());
    }

    ensure_install_dir_writable(target_dir)?;

    // 先在目标卷上准备好 `.new` 副本，确保后续切换全是同卷原子 rename（支持 C:\ 暂存 -> D:\ 安装目录）。
    let exe_new = target_dir.join("nova-lite.exe.new");
    let ui_new = target_dir.join("ui.new");
    let ext_parent = target_dir.join("extensions");
    let ext_new = ext_parent.join("nova-chrome.new");

    remove_path_any(&exe_new);
    remove_path_any(&ui_new);
    remove_path_any(&ext_new);

    let prep_result = (|| -> Result<(), String> {
        if has_exe {
            let expected_len = std::fs::metadata(&staged_exe)
                .map_err(|e| format!("读取暂存 exe 大小失败：{e}"))?
                .len();
            let written = std::fs::copy(&staged_exe, &exe_new)
                .map_err(|e| format!("预拷贝新版 exe 失败：{e}"))?;
            if written != expected_len {
                return Err(format!("预拷贝新版 exe 不完整：{written}/{expected_len}"));
            }
        }
        if has_ui {
            copy_dir_recursive(&staged_ui, &ui_new)?;
        }
        if has_ext {
            std::fs::create_dir_all(&ext_parent)
                .map_err(|e| format!("创建 extensions 目录失败：{e}"))?;
            copy_dir_recursive(&staged_ext, &ext_new)?;
        }
        Ok(())
    })();

    if let Err(err) = prep_result {
        remove_path_any(&exe_new);
        remove_path_any(&ui_new);
        remove_path_any(&ext_new);
        return Err(err);
    }

    // 执行顺序：记录每个已替换项 (target, backup_old, had_original)，失败时逆序全量回滚。
    let mut swapped: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    let swap_one = |target: PathBuf,
                    new_staged: PathBuf,
                    backup_old: PathBuf,
                    swapped: &mut Vec<(PathBuf, PathBuf, bool)>|
     -> Result<(), String> {
        remove_path_any(&backup_old);
        let had_original = target.exists();
        if had_original {
            rename_with_retry(&target, &backup_old)?;
        }
        if let Err(err) = rename_with_retry(&new_staged, &target) {
            if had_original {
                let _ = rename_with_retry(&backup_old, &target);
            }
            return Err(err);
        }
        swapped.push((target, backup_old, had_original));
        Ok(())
    };

    let swap_result = (|| -> Result<(), String> {
        if has_exe {
            swap_one(
                target_dir.join("nova-lite.exe"),
                exe_new.clone(),
                target_dir.join("nova-lite.exe.old"),
                &mut swapped,
            )?;
        }
        if has_ui {
            swap_one(
                target_dir.join("ui"),
                ui_new.clone(),
                target_dir.join("ui.old"),
                &mut swapped,
            )?;
        }
        if has_ext {
            swap_one(
                ext_parent.join("nova-chrome"),
                ext_new.clone(),
                ext_parent.join("nova-chrome.old"),
                &mut swapped,
            )?;
        }
        Ok(())
    })();

    if let Err(err) = swap_result {
        for (target, backup_old, had_original) in swapped.into_iter().rev() {
            remove_path_any(&target);
            if had_original && backup_old.exists() {
                let _ = rename_with_retry(&backup_old, &target);
            }
        }
        remove_path_any(&exe_new);
        remove_path_any(&ui_new);
        remove_path_any(&ext_new);
        return Err(err);
    }

    Ok(())
}

/// 纯 Win32 (`kernel32.dll`) 等待父进程退出（Win7 SP1 100% 兼容）。
#[cfg(windows)]
fn wait_for_parent_exit(parent_pid: u32, timeout_ms: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    const SYNCHRONIZE: u32 = 0x0010_0000;
    if parent_pid == 0 {
        return;
    }
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, parent_pid);
        if !handle.is_null() {
            let _ = WaitForSingleObject(handle, timeout_ms);
            CloseHandle(handle);
        }
    }
}

#[cfg(not(windows))]
fn wait_for_parent_exit(parent_pid: u32, timeout_ms: u32) {
    if parent_pid == 0 {
        return;
    }
    let started = std::time::Instant::now();
    let max_wait = std::time::Duration::from_millis(timeout_ms as u64);
    while started.elapsed() < max_wait {
        // On Unix, wait briefly if parent process still exists.
        if !Path::new(&format!("/proc/{parent_pid}")).exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn spawn_relaunched_app(target_dir: &Path) -> Result<(), String> {
    let exe = target_dir.join("nova-lite.exe");
    let mut cmd = Command::new(&exe);
    cmd.current_dir(target_dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("拉起新版程序失败（{}）：{e}", exe.display()))
}

/// 供 `main.rs` `--apply-update` CLI 子模式调用：
/// 等待旧进程退出 → 原子替换白名单组件（失败自动回滚）→ 可选拉起新版程序。
pub fn run_apply_update_cli(args: ApplyUpdateArgs) -> Result<(), String> {
    wait_for_parent_exit(args.parent_pid, 120_000);
    apply_staged_directory_swap(&args.target_dir, &args.staging_dir)?;
    if args.relaunch {
        if let Err(err) = spawn_relaunched_app(&args.target_dir) {
            // 若新版拉起失败，尽力恢复旧版全部已替换组件并重新拉起旧版
            for (target, old) in [
                (
                    args.target_dir.join("extensions").join("nova-chrome"),
                    args.target_dir.join("extensions").join("nova-chrome.old"),
                ),
                (args.target_dir.join("ui"), args.target_dir.join("ui.old")),
                (
                    args.target_dir.join("nova-lite.exe"),
                    args.target_dir.join("nova-lite.exe.old"),
                ),
            ] {
                if old.exists() {
                    remove_path_any(&target);
                    let _ = rename_with_retry(&old, &target);
                }
            }
            let _ = spawn_relaunched_app(&args.target_dir);
            return Err(err);
        }
    }
    Ok(())
}

/// 主程序启动时静默清理上次升级残留的 `*.old` 备份文件/目录。
pub fn cleanup_old_backups(app_dir: &Path) {
    remove_path_any(&app_dir.join("nova-lite.exe.old"));
    remove_path_any(&app_dir.join("ui.old"));
    remove_path_any(&app_dir.join("extensions").join("nova-chrome.old"));
    remove_path_any(&app_dir.join("nova-lite.exe.new"));
    remove_path_any(&app_dir.join("ui.new"));
    remove_path_any(&app_dir.join("extensions").join("nova-chrome.new"));
}

/// 应用已暂存的更新：
/// - `uiOnly == true`：进程内原子热替换 `ui/`（及 `extensions/nova-chrome/`），不重启 exe；
/// - `uiOnly == false`：拉起暂存目录新版 `nova-lite.exe --apply-update ... --relaunch`，
///   发送 `restarting` 事件后延迟 250ms 优雅退出，确保 HTTP RPC 响应与 WS 事件完整送达前端。
pub async fn apply_staged(host: &CoreHost) -> Result<Value, String> {
    let _guard = UPDATE_OPERATION_LOCK.lock().await;
    let data_dir = host.state().config_dir.clone();
    let local = tokio::task::spawn_blocking(detect_local_install)
        .await
        .map_err(|e| e.to_string())??;
    let marker = valid_staged(&data_dir, &local).ok_or("没有已下载并校验就绪的更新")?;

    if let Some(latest) = latest_discovered_build() {
        if !staged_is_latest_discovered(&marker.build_id, Some(&latest)) {
            return Err(format!(
                "已发现更新版本 {latest}，将跳过旧的暂存版本 {}，请等待最新版下载完成",
                marker.build_id
            ));
        }
    }

    let staging_dir = PathBuf::from(&marker.staging_dir);
    ensure_install_dir_writable(&local.app_dir)?;

    let display_ver = if marker.release_tag.starts_with('v')
        && !marker.version.is_empty()
        && marker.version != compiled_version()
    {
        marker.version.clone()
    } else {
        marker.build_id.clone()
    };

    host.emit(
        EV_PROGRESS,
        json!({
            "phase": "applying",
            "downloaded": 1,
            "total": 1,
            "version": display_ver,
            "buildId": marker.build_id,
            "isDelta": marker.is_delta,
            "uiOnly": marker.ui_only,
        }),
    );

    // 仅前端 ui（或 ui+ext）变更：免重启原子热更！
    if marker.ui_only && marker.exe_sha256.is_none() {
        let app_dir = local.app_dir.clone();
        let stage_clone = staging_dir.clone();
        tokio::task::spawn_blocking(move || apply_staged_directory_swap(&app_dir, &stage_clone))
            .await
            .map_err(|e| e.to_string())??;
        clear_marker_and_staging(&data_dir, Some(&staging_dir));
        cleanup_old_backups(&local.app_dir);
        return Ok(json!({
            "applied": true,
            "restarting": false,
            "uiOnly": true,
            "version": display_ver,
            "buildId": marker.build_id,
        }));
    }

    // 含 nova-lite.exe 变更：由暂存目录的新版 exe 作为更新助手完成替换并重启。
    let helper_exe = staging_dir.join("nova-lite.exe");
    if !helper_exe.is_file() {
        return Err("暂存目录缺少 nova-lite.exe".into());
    }
    validate_staged_exe(&helper_exe)?;

    // 记录升级前活跃会话 ID，并同步刷盘，避免丢最近几百毫秒的会话数据。
    let active_thread = host.state().active_thread.lock().unwrap().clone();
    write_restore_thread(&data_dir, active_thread.as_deref());
    host.state().store.lock().unwrap().save_now();
    host.state().usage.lock().unwrap().flush();

    let mut cmd = Command::new(&helper_exe);
    cmd.arg("--apply-update")
        .arg("--target-dir")
        .arg(&local.app_dir)
        .arg("--staging-dir")
        .arg(&staging_dir)
        .arg("--parent-pid")
        .arg(std::process::id().to_string())
        .arg("--relaunch");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn()
        .map_err(|e| format!("启动更新助手失败：{e}"))?;

    host.emit(
        EV_PROGRESS,
        json!({
            "phase": "restarting",
            "downloaded": 1,
            "total": 1,
            "version": display_ver,
            "buildId": marker.build_id,
            "isDelta": marker.is_delta,
            "uiOnly": false,
        }),
    );

    // 延迟 250ms 优雅退出，保证本次 HTTP RPC 200 响应与 WS `restarting` 事件送达前端。
    let exit_host = host.clone();
    host.spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        crate::core_ops::shutdown(&exit_host);
        std::process::exit(0);
    });

    Ok(json!({
        "applied": true,
        "restarting": true,
        "uiOnly": false,
        "version": display_ver,
        "buildId": marker.build_id,
    }))
}

/// 启动与原版 Nova 一致的两个后台自动更新协程：
/// 1) 启动延迟 3s + 每 10 分钟静默检查并增量下载暂存，就绪后推送 `update:available`；
/// 2) 启动延迟 60s + 每 60s 检测空闲且已暂存最新版时推送 `update:prompt`（每个 `buildId` 每次运行一次）。
pub fn start_background_tasks(host: CoreHost) {
    if matches!(
        std::env::var("NOVA_DISABLE_AUTO_UPDATE").ok().as_deref(),
        Some("1" | "true" | "TRUE")
    ) {
        return;
    }

    // 协程 1：静默检查 + 增量下载暂存
    let check_host = host.clone();
    host.spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        loop {
            if let Ok(info) = check(&check_host).await {
                if info["hasUpdate"].as_bool().unwrap_or(false) {
                    if info["staged"].as_bool().unwrap_or(false) {
                        check_host.emit(EV_AVAILABLE, info);
                    } else if let Ok(res) = download_and_stage(&check_host).await {
                        if res["ready"].as_bool().unwrap_or(false) {
                            if let Ok(info2) = check(&check_host).await {
                                if info2["staged"].as_bool().unwrap_or(false) {
                                    check_host.emit(EV_AVAILABLE, info2);
                                }
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(10 * 60)).await;
        }
    });

    // 协程 2：空闲（无会话运行）+ 已暂存最新版 → 弹窗确认（每个 buildId 仅一次）
    let prompt_host = host.clone();
    host.spawn(async move {
        let mut prompted: Option<String> = None;
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            if let Some(build_id) = staged_upgrade_build_id(&prompt_host) {
                let idle = !prompt_host.any_thread_running();
                if idle && prompted.as_deref() != Some(build_id.as_str()) {
                    if let Ok(info) = check(&prompt_host).await {
                        let is_same_staged = info["staged"].as_bool().unwrap_or(false)
                            && info["buildId"].as_str() == Some(build_id.as_str());
                        if is_same_staged {
                            prompt_host.emit(EV_PROMPT, info);
                            prompted = Some(build_id);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 构造一个可通过 `validate_pe_image` 的最小合法 x64 PE 镜像（带可定制填充字节用于差分测试）。
    fn minimal_valid_pe_x64(payload: &[u8]) -> Vec<u8> {
        // DOS header (0x40) + PE signature (4) + COFF header (20) + Optional header (0x10) + 1 section header (40) = 0x90
        let raw_ptr = 0x200usize;
        let raw_size = payload.len().max(64);
        let mut bytes = vec![0u8; raw_ptr + raw_size];
        bytes[0..2].copy_from_slice(b"MZ");
        let pe_off = 0x40u32;
        bytes[0x3c..0x40].copy_from_slice(&pe_off.to_le_bytes());
        let p = pe_off as usize;
        bytes[p..p + 4].copy_from_slice(b"PE\0\0");
        // Machine = x64 (0x8664)
        bytes[p + 4..p + 6].copy_from_slice(&0x8664u16.to_le_bytes());
        // NumberOfSections = 1
        bytes[p + 6..p + 8].copy_from_slice(&1u16.to_le_bytes());
        // SizeOfOptionalHeader = 0x10
        bytes[p + 20..p + 22].copy_from_slice(&0x10u16.to_le_bytes());
        // Optional header magic = PE32+ (0x020b)
        bytes[p + 24..p + 26].copy_from_slice(&0x020bu16.to_le_bytes());
        // Section header starts at p + 24 + 0x10
        let sec = p + 24 + 0x10;
        bytes[sec..sec + 5].copy_from_slice(b".text");
        bytes[sec + 16..sec + 20].copy_from_slice(&(raw_size as u32).to_le_bytes());
        bytes[sec + 20..sec + 24].copy_from_slice(&(raw_ptr as u32).to_le_bytes());
        bytes[raw_ptr..raw_ptr + payload.len()].copy_from_slice(payload);
        bytes
    }

    fn make_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, data) in entries {
                zip.start_file(*name, opts).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    async fn spawn_mock_http(
        build_routes: impl FnOnce(String) -> HashMap<String, (u16, Vec<u8>)>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes = Arc::new(build_routes(base.clone()));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut req = vec![0u8; 8192];
                    let Ok(n) = stream.read(&mut req).await else {
                        return;
                    };
                    let head = String::from_utf8_lossy(&req[..n]);
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, body) = routes
                        .get(path)
                        .cloned()
                        .unwrap_or_else(|| (404, b"not found".to_vec()));
                    let status_text = match status {
                        200 => "OK",
                        404 => "Not Found",
                        _ => "Error",
                    };
                    let header = format!(
                        "HTTP/1.1 {status} {status_text}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        base
    }

    #[test]
    fn tree_sha256_matches_canonical_cross_language_vector() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/b.txt"), b"world\n").unwrap();
        std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
        let hash = tree_sha256(dir.path()).unwrap();
        // 与 scripts/package_win7.py 交叉锁定的标准测试向量一致
        assert_eq!(
            hash,
            "94fa68a5eb6bdbd899339a529bfa5eb17eccfd7e186fd5c42eafb2388a09930c"
        );
    }

    #[test]
    fn binary_delta_round_trips_and_rejects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("old.bin");
        let new_path = dir.path().join("new.bin");
        let patch_path = dir.path().join("delta.patch");
        let out_path = dir.path().join("rebuilt.bin");

        let mut old_data = vec![0x41u8; 64 * 1024];
        for (i, b) in old_data.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut new_data = old_data.clone();
        new_data[1000..1032].copy_from_slice(b"NOVA_LITE_INCREMENTAL_PATCH_V2!!");
        new_data.extend_from_slice(b"trailing-new-section-bytes");

        std::fs::write(&old_path, &old_data).unwrap();
        std::fs::write(&new_path, &new_data).unwrap();
        let expected_sha = bytes_sha256(&new_data);

        make_delta_file(&old_path, &new_path, &patch_path).unwrap();
        let patch_size = std::fs::metadata(&patch_path).unwrap().len();
        assert!(
            patch_size < (new_data.len() as u64) / 4,
            "expected compact delta patch, got {patch_size} vs {}",
            new_data.len()
        );

        apply_delta_file(&old_path, &patch_path, &out_path, &expected_sha).unwrap();
        assert_eq!(std::fs::read(&out_path).unwrap(), new_data);

        // 错误预期哈希必须拒绝
        assert!(apply_delta_file(&old_path, &patch_path, &out_path, &"0".repeat(64)).is_err());

        // 篡改补丁字节必须拒绝
        let mut bad_patch = std::fs::read(&patch_path).unwrap();
        let mid = bad_patch.len() / 2;
        bad_patch[mid] ^= 0xff;
        let bad_patch_path = dir.path().join("bad.patch");
        std::fs::write(&bad_patch_path, &bad_patch).unwrap();
        assert!(apply_delta_file(&old_path, &bad_patch_path, &out_path, &expected_sha).is_err());
    }

    #[test]
    fn update_plan_distinguishes_up_to_date_ui_only_delta_and_full_exe_fallback() {
        let local = LocalInstallSnapshot {
            app_dir: PathBuf::from("."),
            exe_path: PathBuf::from("nova-lite.exe"),
            exe_sha256: "exe_old".into(),
            ui_sha256: Some("ui_v1".into()),
            ext_sha256: Some("ext_v1".into()),
        };
        let base_manifest = UpdateManifest {
            schema_version: 1,
            version: "0.1.0".into(),
            build_id: "0.1.0+aaa1111".into(),
            commit_sha: "aaa1111".into(),
            published_at: "2026-12-05T10:00:00Z".into(),
            release_tag: "latest".into(),
            release_notes: String::new(),
            components: ManifestComponents {
                exe: ComponentArtifact {
                    sha256: "exe_old".into(),
                    size: 10_000_000,
                    asset: "nova-lite-exe.zip".into(),
                    url: "http://example/exe.zip".into(),
                },
                ui: ComponentArtifact {
                    sha256: "ui_v1".into(),
                    size: 800_000,
                    asset: "nova-lite-ui.zip".into(),
                    url: "http://example/ui.zip".into(),
                },
                ext: ComponentArtifact {
                    sha256: "ext_v1".into(),
                    size: 50_000,
                    asset: "nova-lite-ext.zip".into(),
                    url: "http://example/ext.zip".into(),
                },
            },
            deltas: vec![],
        };

        // 1. 三者一致 → 无更新
        let p0 = UpdatePlan::compute(&local, &base_manifest);
        assert!(!p0.has_update && !p0.ui_only && !p0.is_delta && p0.download_bytes == 0);

        // 2. 仅 UI 变化 → uiOnly=true，下载字节仅 800KB
        let mut m_ui = base_manifest.clone();
        m_ui.components.ui.sha256 = "ui_v2".into();
        let p_ui = UpdatePlan::compute(&local, &m_ui);
        assert!(p_ui.has_update && p_ui.ui_only && !p_ui.is_delta);
        assert_eq!(p_ui.download_bytes, 800_000);
        assert_eq!(p_ui.changed_components, vec!["ui"]);

        // 3. exe 变化且命中 delta → isDelta=true，下载字节取 delta.size
        let mut m_delta = base_manifest.clone();
        m_delta.components.exe.sha256 = "exe_new".into();
        m_delta.deltas.push(DeltaArtifact {
            component: "exe".into(),
            from_sha256: "exe_old".into(),
            to_sha256: "exe_new".into(),
            patch_sha256: "patch_sha".into(),
            size: 1_500_000,
            asset: "nova-lite-delta.patch".into(),
            url: "http://example/delta.patch".into(),
        });
        let p_delta = UpdatePlan::compute(&local, &m_delta);
        assert!(p_delta.has_update && !p_delta.ui_only && p_delta.is_delta);
        assert_eq!(p_delta.download_bytes, 1_500_000);

        // 4. exe 变化但跨版本无匹配 delta → 自动走 exe.zip
        let mut m_no_delta = m_delta.clone();
        m_no_delta.deltas[0].from_sha256 = "some_other_exe".into();
        let p_full = UpdatePlan::compute(&local, &m_no_delta);
        assert!(p_full.has_update && !p_full.ui_only && !p_full.is_delta);
        assert_eq!(p_full.download_bytes, 10_000_000);
    }

    #[tokio::test]
    async fn download_and_stage_uses_delta_and_falls_back_to_exe_zip_on_corrupt_patch() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("app");
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(app_dir.join("ui")).unwrap();
        std::fs::create_dir_all(app_dir.join("extensions/nova-chrome")).unwrap();

        let old_exe = minimal_valid_pe_x64(&vec![0x11u8; 8192]);
        let new_exe = minimal_valid_pe_x64(&vec![0x22u8; 8192]);
        let old_exe_path = app_dir.join("nova-lite.exe");
        let new_exe_tmp = dir.path().join("new-exe.bin");
        let patch_tmp = dir.path().join("good.patch");
        std::fs::write(&old_exe_path, &old_exe).unwrap();
        std::fs::write(&new_exe_tmp, &new_exe).unwrap();
        make_delta_file(&old_exe_path, &new_exe_tmp, &patch_tmp).unwrap();
        let good_patch = std::fs::read(&patch_tmp).unwrap();

        std::fs::write(app_dir.join("ui/index.html"), b"<h1>v1</h1>").unwrap();
        std::fs::write(
            app_dir.join("extensions/nova-chrome/manifest.json"),
            b"{\"version\":\"0.2.14\"}",
        )
        .unwrap();

        let local = LocalInstallSnapshot {
            app_dir: app_dir.clone(),
            exe_path: old_exe_path.clone(),
            exe_sha256: bytes_sha256(&old_exe),
            ui_sha256: Some(tree_sha256(&app_dir.join("ui")).unwrap()),
            ext_sha256: Some(tree_sha256(&app_dir.join("extensions/nova-chrome")).unwrap()),
        };

        let new_ui_dir = dir.path().join("new_ui");
        std::fs::create_dir_all(&new_ui_dir).unwrap();
        std::fs::write(new_ui_dir.join("index.html"), b"<h1>v2</h1>").unwrap();
        let new_ui_sha = tree_sha256(&new_ui_dir).unwrap();
        let new_ui_zip = make_zip_bytes(&[("ui/index.html", b"<h1>v2</h1>")]);
        let new_exe_zip = make_zip_bytes(&[("nova-lite.exe", &new_exe)]);

        // Case A: 命中有效差分补丁 + 同步更新 UI（不下载未变的 ext）
        let base_a = {
            let new_exe_sha = bytes_sha256(&new_exe);
            let old_exe_sha = local.exe_sha256.clone();
            let ui_sha = new_ui_sha.clone();
            let ext_sha = local.ext_sha256.clone().unwrap();
            let patch_sha = bytes_sha256(&good_patch);
            let patch_bytes = good_patch.clone();
            let ui_zip = new_ui_zip.clone();
            let exe_zip_len = new_exe_zip.len() as u64;
            spawn_mock_http(move |base| {
                let manifest = UpdateManifest {
                    schema_version: 1,
                    version: "0.2.0".into(),
                    build_id: "0.2.0+delta01".into(),
                    commit_sha: "delta01".into(),
                    published_at: "2026-12-05T10:00:00Z".into(),
                    release_tag: "latest".into(),
                    release_notes: "delta test".into(),
                    components: ManifestComponents {
                        exe: ComponentArtifact {
                            sha256: new_exe_sha.clone(),
                            size: exe_zip_len,
                            asset: "nova-lite-exe.zip".into(),
                            url: format!("{base}/exe.zip"), // 404 — 证明走的是 delta 而非 exe.zip
                        },
                        ui: ComponentArtifact {
                            sha256: ui_sha,
                            size: ui_zip.len() as u64,
                            asset: "nova-lite-ui.zip".into(),
                            url: format!("{base}/ui.zip"),
                        },
                        ext: ComponentArtifact {
                            sha256: ext_sha,
                            size: 100,
                            asset: "nova-lite-ext.zip".into(),
                            url: format!("{base}/ext.zip"), // 404 — 证明未变组件不下载
                        },
                    },
                    deltas: vec![DeltaArtifact {
                        component: "exe".into(),
                        from_sha256: old_exe_sha,
                        to_sha256: new_exe_sha,
                        patch_sha256: patch_sha,
                        size: patch_bytes.len() as u64,
                        asset: "good.patch".into(),
                        url: format!("{base}/good.patch"),
                    }],
                };
                HashMap::from([
                    (
                        "/update-manifest.json".into(),
                        (200, serde_json::to_vec(&manifest).unwrap()),
                    ),
                    ("/good.patch".into(), (200, patch_bytes)),
                    ("/ui.zip".into(), (200, ui_zip)),
                ])
            })
            .await
        };

        let mut phases = Vec::new();
        let res = download_and_stage_with_install(
            &data_dir,
            &local,
            &format!("{base_a}/update-manifest.json"),
            |phase, _, _, _, _, _, _| phases.push(phase.to_string()),
        )
        .await
        .unwrap();
        assert_eq!(res["ready"], json!(true));
        assert_eq!(res["isDelta"], json!(true));
        assert_eq!(res["uiOnly"], json!(false));
        assert!(phases.contains(&"patching".to_string()));
        assert!(phases.contains(&"staged".to_string()));
        let staged = valid_staged(&data_dir, &local).unwrap();
        assert_eq!(staged.build_id, "0.2.0+delta01");
        assert_eq!(
            std::fs::read(Path::new(&staged.staging_dir).join("nova-lite.exe")).unwrap(),
            new_exe
        );

        // Case B: 补丁损坏时自动回退下载 `nova-lite-exe.zip`
        let base_b = {
            let new_exe_sha = bytes_sha256(&new_exe);
            let old_exe_sha = local.exe_sha256.clone();
            let ui_sha = new_ui_sha.clone();
            let ext_sha = local.ext_sha256.clone().unwrap();
            let patch_sha = bytes_sha256(&good_patch);
            let exe_zip = new_exe_zip.clone();
            let ui_zip = new_ui_zip.clone();
            spawn_mock_http(move |base| {
                let manifest = UpdateManifest {
                    schema_version: 1,
                    version: "0.2.0".into(),
                    build_id: "0.2.0+fallback02".into(),
                    commit_sha: "fallback02".into(),
                    published_at: "2026-12-05T10:00:00Z".into(),
                    release_tag: "latest".into(),
                    release_notes: "fallback test".into(),
                    components: ManifestComponents {
                        exe: ComponentArtifact {
                            sha256: new_exe_sha.clone(),
                            size: exe_zip.len() as u64,
                            asset: "nova-lite-exe.zip".into(),
                            url: format!("{base}/exe.zip"),
                        },
                        ui: ComponentArtifact {
                            sha256: ui_sha,
                            size: ui_zip.len() as u64,
                            asset: "nova-lite-ui.zip".into(),
                            url: format!("{base}/ui.zip"),
                        },
                        ext: ComponentArtifact {
                            sha256: ext_sha,
                            size: 100,
                            asset: "nova-lite-ext.zip".into(),
                            url: format!("{base}/ext.zip"),
                        },
                    },
                    deltas: vec![DeltaArtifact {
                        component: "exe".into(),
                        from_sha256: old_exe_sha,
                        to_sha256: new_exe_sha,
                        patch_sha256: patch_sha,
                        size: 17,
                        asset: "corrupt.patch".into(),
                        url: format!("{base}/corrupt.patch"),
                    }],
                };
                HashMap::from([
                    (
                        "/update-manifest.json".into(),
                        (200, serde_json::to_vec(&manifest).unwrap()),
                    ),
                    ("/corrupt.patch".into(), (200, b"not-a-valid-patch".to_vec())),
                    ("/exe.zip".into(), (200, exe_zip)),
                    ("/ui.zip".into(), (200, ui_zip)),
                ])
            })
            .await
        };

        let res_b = download_and_stage_with_install(
            &data_dir,
            &local,
            &format!("{base_b}/update-manifest.json"),
            |_, _, _, _, _, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(res_b["ready"], json!(true));
        assert_eq!(res_b["isDelta"], json!(false));
        let staged_b = valid_staged(&data_dir, &local).unwrap();
        assert_eq!(staged_b.build_id, "0.2.0+fallback02");
        assert_eq!(
            std::fs::read(Path::new(&staged_b.staging_dir).join("nova-lite.exe")).unwrap(),
            new_exe
        );

        // Case C: 纯 UI 变化 → uiOnly=true，只下载 ui.zip 且热替换不触碰 nova-lite.exe
        let base_c = {
            let exe_sha = local.exe_sha256.clone();
            let ui_sha = new_ui_sha.clone();
            let ext_sha = local.ext_sha256.clone().unwrap();
            let ui_zip = new_ui_zip.clone();
            spawn_mock_http(move |base| {
                let manifest = UpdateManifest {
                    schema_version: 1,
                    version: "0.2.0".into(),
                    build_id: "0.2.0+uionly03".into(),
                    commit_sha: "uionly03".into(),
                    published_at: "2026-12-05T10:00:00Z".into(),
                    release_tag: "latest".into(),
                    release_notes: "ui only".into(),
                    components: ManifestComponents {
                        exe: ComponentArtifact {
                            sha256: exe_sha,
                            size: 9_999_999,
                            asset: "nova-lite-exe.zip".into(),
                            url: format!("{base}/exe.zip"), // 404 — 不应下载
                        },
                        ui: ComponentArtifact {
                            sha256: ui_sha,
                            size: ui_zip.len() as u64,
                            asset: "nova-lite-ui.zip".into(),
                            url: format!("{base}/ui.zip"),
                        },
                        ext: ComponentArtifact {
                            sha256: ext_sha,
                            size: 100,
                            asset: "nova-lite-ext.zip".into(),
                            url: format!("{base}/ext.zip"),
                        },
                    },
                    deltas: vec![],
                };
                HashMap::from([
                    (
                        "/update-manifest.json".into(),
                        (200, serde_json::to_vec(&manifest).unwrap()),
                    ),
                    ("/ui.zip".into(), (200, ui_zip)),
                ])
            })
            .await
        };

        let res_c = download_and_stage_with_install(
            &data_dir,
            &local,
            &format!("{base_c}/update-manifest.json"),
            |_, _, _, _, _, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(res_c["ready"], json!(true));
        assert_eq!(res_c["uiOnly"], json!(true));
        assert_eq!(res_c["isDelta"], json!(false));
        let staged_c = valid_staged(&data_dir, &local).unwrap();
        assert!(staged_c.ui_only && staged_c.exe_sha256.is_none());
        apply_staged_directory_swap(&app_dir, Path::new(&staged_c.staging_dir)).unwrap();
        assert_eq!(std::fs::read(&old_exe_path).unwrap(), old_exe);
        assert_eq!(std::fs::read(app_dir.join("ui/index.html")).unwrap(), b"<h1>v2</h1>");
    }

    #[test]
    fn atomic_swap_replaces_only_allowed_components_preserves_runtimes_and_cleans_backups() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("install");
        let staging = dir.path().join("staging");

        std::fs::create_dir_all(target.join("ui")).unwrap();
        std::fs::create_dir_all(target.join("extensions/nova-chrome")).unwrap();
        std::fs::create_dir_all(target.join("supermium")).unwrap();
        std::fs::create_dir_all(target.join("runtimes/bin")).unwrap();

        let old_exe = minimal_valid_pe_x64(b"OLD_EXE_BYTES_1111");
        let new_exe = minimal_valid_pe_x64(b"NEW_EXE_BYTES_2222");
        std::fs::write(target.join("nova-lite.exe"), &old_exe).unwrap();
        std::fs::write(target.join("ui/index.html"), b"old-ui").unwrap();
        std::fs::write(target.join("extensions/nova-chrome/manifest.json"), b"old-ext").unwrap();
        std::fs::write(target.join("supermium/chrome.exe"), b"keep-supermium").unwrap();
        std::fs::write(target.join("runtimes/bin/rg.exe"), b"keep-rg").unwrap();

        std::fs::create_dir_all(staging.join("ui")).unwrap();
        std::fs::create_dir_all(staging.join("extensions/nova-chrome")).unwrap();
        std::fs::write(staging.join("nova-lite.exe"), &new_exe).unwrap();
        std::fs::write(staging.join("ui/index.html"), b"new-ui").unwrap();
        std::fs::write(staging.join("extensions/nova-chrome/manifest.json"), b"new-ext").unwrap();
        // 即使暂存里意外放了 supermium 或 runtimes，也不允许覆盖目标目录
        std::fs::create_dir_all(staging.join("supermium")).unwrap();
        std::fs::write(staging.join("supermium/chrome.exe"), b"MUST_NOT_OVERWRITE").unwrap();

        run_apply_update_cli(ApplyUpdateArgs {
            target_dir: target.clone(),
            staging_dir: staging.clone(),
            parent_pid: 0,
            relaunch: false,
        })
        .unwrap();

        assert_eq!(std::fs::read(target.join("nova-lite.exe")).unwrap(), new_exe);
        assert_eq!(std::fs::read(target.join("ui/index.html")).unwrap(), b"new-ui");
        assert_eq!(
            std::fs::read(target.join("extensions/nova-chrome/manifest.json")).unwrap(),
            b"new-ext"
        );
        // supermium 和 runtimes 必须完好无损
        assert_eq!(
            std::fs::read(target.join("supermium/chrome.exe")).unwrap(),
            b"keep-supermium"
        );
        assert_eq!(
            std::fs::read(target.join("runtimes/bin/rg.exe")).unwrap(),
            b"keep-rg"
        );
        // .old 备份存在并可被启动清理函数移除
        assert!(target.join("nova-lite.exe.old").is_file());
        assert!(target.join("ui.old").is_dir());
        assert!(target.join("extensions/nova-chrome.old").is_dir());

        cleanup_old_backups(&target);
        assert!(!target.join("nova-lite.exe.old").exists());
        assert!(!target.join("ui.old").exists());
        assert!(!target.join("extensions/nova-chrome.old").exists());
    }

    #[test]
    fn failed_swap_leaves_original_install_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("install");
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(target.join("ui")).unwrap();
        std::fs::create_dir_all(staging.join("ui")).unwrap();

        let old_exe = minimal_valid_pe_x64(b"ORIG_EXE");
        std::fs::write(target.join("nova-lite.exe"), &old_exe).unwrap();
        std::fs::write(target.join("ui/index.html"), b"orig-ui").unwrap();

        // 暂存一个无效 PE 头 exe + 合法 ui → 必须在校验阶段拒绝，原安装零改动
        std::fs::write(staging.join("nova-lite.exe"), b"corrupted-not-pe").unwrap();
        std::fs::write(staging.join("ui/index.html"), b"new-ui").unwrap();

        assert!(apply_staged_directory_swap(&target, &staging).is_err());
        assert_eq!(std::fs::read(target.join("nova-lite.exe")).unwrap(), old_exe);
        assert_eq!(std::fs::read(target.join("ui/index.html")).unwrap(), b"orig-ui");
    }

    #[test]
    fn latest_discovered_guard_blocks_intermediate_staged_build() {
        assert!(staged_is_latest_discovered("0.1.0+aaa", None));
        assert!(staged_is_latest_discovered("0.1.0+bbb", Some("0.1.0+bbb")));
        assert!(!staged_is_latest_discovered("0.1.0+aaa", Some("0.1.0+bbb")));
    }

    #[test]
    fn proxy_forbidden_retry_policy_matches_upstream() {
        assert!(should_retry_without_proxy(reqwest::StatusCode::FORBIDDEN, true));
        assert!(!should_retry_without_proxy(reqwest::StatusCode::FORBIDDEN, false));
        assert!(!should_retry_without_proxy(reqwest::StatusCode::BAD_GATEWAY, true));
    }
}
