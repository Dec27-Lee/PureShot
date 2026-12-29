use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect};
use pureshot_ui::canvas::session_io::{decode_annotations, encode_annotations};
use tracing::warn;

use crate::canvas::Annotation;
use crate::config::AppConfig;

/// 历史记录分类（索引第 10 列；旧索引缺列时按 `kind` 文本推断）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryCategory {
    /// 普通截图（保存 / 复制 / 贴图等）。
    Capture,
    /// 长截图结果。
    LongStitch,
    /// 图片编辑器导出的结果。
    ImageEdit,
}

impl HistoryCategory {
    #[allow(dead_code)]
    pub const ALL: [Self; 3] = [Self::Capture, Self::LongStitch, Self::ImageEdit];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::LongStitch => "long",
            Self::ImageEdit => "edit",
        }
    }

    #[allow(dead_code)]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Capture => "截图",
            Self::LongStitch => "长图",
            Self::ImageEdit => "图片编辑",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "capture" | "shot" | "screenshot" => Some(Self::Capture),
            "long" | "long_stitch" | "long-stitch" | "stitch" => Some(Self::LongStitch),
            "edit" | "image_edit" | "image-edit" => Some(Self::ImageEdit),
            _ => None,
        }
    }

    /// 兼容旧索引（无分类列）与既有归档入口：按 `kind` 文本推断分类。
    pub fn from_kind(kind: &str) -> Self {
        let k = kind.trim();
        if k.contains("长图") || k.contains("长截图") {
            Self::LongStitch
        } else if k.contains("编辑") {
            Self::ImageEdit
        } else {
            Self::Capture
        }
    }
}

/// 历史列表筛选器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryFilter {
    All,
    Capture,
    LongStitch,
    ImageEdit,
}

impl HistoryFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Capture, Self::LongStitch, Self::ImageEdit];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Capture => "截图",
            Self::LongStitch => "长图",
            Self::ImageEdit => "图片编辑",
        }
    }

    pub const fn category(self) -> Option<HistoryCategory> {
        match self {
            Self::All => None,
            Self::Capture => Some(HistoryCategory::Capture),
            Self::LongStitch => Some(HistoryCategory::LongStitch),
            Self::ImageEdit => Some(HistoryCategory::ImageEdit),
        }
    }

    pub fn matches(self, category: HistoryCategory) -> bool {
        match self.category() {
            Some(expected) => expected == category,
            None => true,
        }
    }

    /// 分类计数（`All` 返回全部条数，其余返回对应分类条数）。
    pub fn count(self, entries: &[HistoryEntry]) -> usize {
        entries.iter().filter(|e| self.matches(e.category)).count()
    }
}

/// 单条截图历史记录元数据。
#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub id: u64,
    pub timestamp: u64,
    pub width: u32,
    pub height: u32,
    pub kind: String,
    pub path: PathBuf,
    /// 是否存在可继续编辑的原始帧与标注会话（`shot_<id>_raw.png` + `shot_<id>.anno`）。
    pub has_session: bool,
    /// 原始截图的屏幕坐标左上角（用于历史「原位贴图」）；旧记录或来源未知时为 `None`。
    pub origin: Option<PhysicalPoint>,
    /// 历史分类（截图 / 长图 / 图片编辑）。
    pub category: HistoryCategory,
}

/// 新写入历史记录的来源元信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRecordMeta {
    pub category: HistoryCategory,
    pub origin: Option<PhysicalPoint>,
}

impl HistoryRecordMeta {
    pub const fn new(category: HistoryCategory, origin: Option<PhysicalPoint>) -> Self {
        Self { category, origin }
    }

    /// 普通截图：分类「截图」，原点取帧 bounds 左上角。
    #[allow(dead_code)]
    pub fn capture(frame: &CapturedFrame) -> Self {
        Self {
            category: HistoryCategory::Capture,
            origin: Some(frame_origin(frame)),
        }
    }
}

fn frame_origin(frame: &CapturedFrame) -> PhysicalPoint {
    PhysicalPoint::new(frame.bounds.x, frame.bounds.y)
}

/// 解析索引中的可选原点列（`origin_x` / `origin_y`），缺列或为空/非法时返回 `None`。
fn parse_origin(origin_x: Option<&&str>, origin_y: Option<&&str>) -> Option<PhysicalPoint> {
    let x = origin_x?.trim().parse::<i32>().ok()?;
    let y = origin_y?.trim().parse::<i32>().ok()?;
    Some(PhysicalPoint::new(x, y))
}

/// 由配置构造历史保留策略（与 main.rs `archive_capture` 口径一致）。
pub fn history_policy_from_config(config: &AppConfig) -> HistoryPolicy {
    HistoryPolicy {
        max_entries: config.history_limit,
        max_age_days: config.history_max_age_days,
        max_disk_bytes: u64::from(config.history_max_disk_mb).saturating_mul(1024 * 1024),
    }
}

/// 历史可编辑会话：原始帧（未合成标注、已按选区裁剪并归一化到本地原点）+ 标注 + 下一个序号。
#[derive(Debug, Clone)]
pub struct HistorySession {
    pub raw_frame: CapturedFrame,
    pub annotations: Vec<crate::canvas::Annotation>,
    pub next_step: u32,
}

/// 历史保留策略：条数上限（最少保留 5 条）、保留天数与磁盘总量上限；0 表示不限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryPolicy {
    pub max_entries: usize,
    pub max_age_days: u32,
    pub max_disk_bytes: u64,
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn index_fingerprint(content: &str) -> (u64, u64) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in content.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (content.len() as u64, hash)
}

/// 本地轻量截图历史仓库：图片以 PNG 落盘，元数据以 TSV 索引维护并自动按上限清理旧文件。
///
/// 索引共 10 列：`id\tts\tw\th\tkind\tpath\thas_session\torigin_x\torigin_y\tcategory`；
/// 兼容旧版 6/7 列（缺 origin 列视为 `None`，缺 category 列按 `kind` 推断）。
pub struct HistoryStore {
    root: PathBuf,
    entries: Vec<HistoryEntry>,
    index_fingerprint: Option<(u64, u64)>,
}

impl HistoryStore {
    pub fn open_default() -> Self {
        Self::open(AppConfig::app_data_dir().join("history"))
    }

    pub fn open(root: PathBuf) -> Self {
        let mut store = Self {
            root,
            entries: Vec::new(),
            index_fingerprint: None,
        };
        store.reload();
        store
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.tsv")
    }

    pub fn reload(&mut self) {
        self.entries.clear();
        let Ok(content) = fs::read_to_string(self.index_path()) else {
            self.index_fingerprint = None;
            return;
        };
        self.index_fingerprint = Some(index_fingerprint(&content));
        let mut any_remapped = false;
        for line in content.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 6 {
                continue;
            }
            let (Ok(id), Ok(ts), Ok(w), Ok(h)) = (
                parts[0].parse::<u64>(),
                parts[1].parse::<u64>(),
                parts[2].parse::<u32>(),
                parts[3].parse::<u32>(),
            ) else {
                continue;
            };
            let raw_path = PathBuf::from(parts[5]);
            let path = if raw_path.is_file() {
                raw_path
            } else if let Some(name) = raw_path.file_name() {
                let relocated = self.root.join(name);
                if relocated.is_file() {
                    any_remapped = true;
                }
                relocated
            } else {
                raw_path
            };
            if path.is_file() {
                let kind = parts[4].to_string();
                let origin = parse_origin(parts.get(7), parts.get(8));
                let category = parts
                    .get(9)
                    .and_then(|value| HistoryCategory::from_key(value))
                    .unwrap_or_else(|| HistoryCategory::from_kind(&kind));
                self.entries.push(HistoryEntry {
                    id,
                    timestamp: ts,
                    width: w,
                    height: h,
                    kind,
                    path,
                    has_session: parts.get(6).is_some_and(|value| *value == "1"),
                    origin,
                    category,
                });
            }
        }
        if any_remapped {
            self.save_index();
        }
    }

    /// 若索引文件被本实例之外写入（如长截图/图片编辑归档使用默认仓库），先重新加载再写入，
    /// 避免内存中过期的条目列表覆盖他人新增的记录。
    fn sync_external(&mut self) {
        let current = fs::read_to_string(self.index_path())
            .ok()
            .map(|content| index_fingerprint(&content));
        if current != self.index_fingerprint {
            self.reload();
        }
    }

    fn save_index(&mut self) {
        let _ = fs::create_dir_all(&self.root);
        let mut out = String::new();
        for e in &self.entries {
            let (origin_x, origin_y) = match e.origin {
                Some(p) => (p.x.to_string(), p.y.to_string()),
                None => (String::new(), String::new()),
            };
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                e.id,
                e.timestamp,
                e.width,
                e.height,
                e.kind,
                e.path.display(),
                if e.has_session { 1 } else { 0 },
                origin_x,
                origin_y,
                e.category.key()
            ));
        }
        if fs::write(self.index_path(), &out).is_ok() {
            self.index_fingerprint = Some(index_fingerprint(&out));
        }
    }

    /// 归档一条新的截图记录并按 `limit`（最少 5 条）裁剪旧记录。
    /// 保留既有入口供测试与兼容使用；壳层统一走 `record_frame_with_policy`。
    #[allow(dead_code)]
    pub fn record_frame(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        limit: usize,
    ) -> std::io::Result<HistoryEntry> {
        self.sync_external();
        let meta =
            HistoryRecordMeta::new(HistoryCategory::from_kind(kind), Some(frame_origin(frame)));
        let entry = self.write_frame(frame, kind, meta)?;

        let max_keep = limit.max(5);
        while self.entries.len() > max_keep {
            if let Some(old) = self.entries.pop() {
                self.remove_entry_files(&old);
            }
        }
        self.save_index();
        Ok(entry)
    }

    /// 写入新记录后按策略清理旧记录（年龄 → 条数 → 磁盘总量）。
    pub fn record_frame_with_policy(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        policy: &HistoryPolicy,
    ) -> std::io::Result<HistoryEntry> {
        self.record_frame_with_session(frame, kind, policy, None)
    }

    /// 写入新记录并在 `session` 存在时一并保存原始帧与标注会话。
    ///
    /// 分类按 `kind` 推断，原点取帧 `bounds` 左上角（普通截图捕获位置）。
    pub fn record_frame_with_session(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        policy: &HistoryPolicy,
        session: Option<HistorySession>,
    ) -> std::io::Result<HistoryEntry> {
        let meta =
            HistoryRecordMeta::new(HistoryCategory::from_kind(kind), Some(frame_origin(frame)));
        self.record_frame_with_meta(frame, kind, policy, meta, session)
    }

    /// 写入新记录（显式指定分类与原点）并按策略清理旧记录。
    pub fn record_frame_with_meta(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        policy: &HistoryPolicy,
        meta: HistoryRecordMeta,
        session: Option<HistorySession>,
    ) -> std::io::Result<HistoryEntry> {
        self.sync_external();
        let mut entry = self.write_frame(frame, kind, meta)?;
        if let Some(session) = session {
            if let Err(err) = self.write_session_files(entry.id, &session) {
                warn!(id = entry.id, "failed to persist history session: {err}");
                let (raw_path, anno_path) = self.session_files(entry.id);
                let _ = fs::remove_file(raw_path);
                let _ = fs::remove_file(anno_path);
            } else {
                entry.has_session = true;
                if let Some(first) = self.entries.first_mut() {
                    if first.id == entry.id {
                        first.has_session = true;
                    }
                }
            }
        }
        self.prune_inner(policy, unix_now_secs());
        self.save_index();
        Ok(entry)
    }

    fn write_frame(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        meta: HistoryRecordMeta,
    ) -> std::io::Result<HistoryEntry> {
        fs::create_dir_all(&self.root)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let id = now.as_millis() as u64;
        let ts = now.as_secs();
        let path = self.root.join(format!("shot_{id}.png"));
        let png_bytes = frame
            .encode_png()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        fs::write(&path, png_bytes)?;

        let entry = HistoryEntry {
            id,
            timestamp: ts,
            width: frame.width(),
            height: frame.height(),
            kind: kind.to_string(),
            path,
            has_session: false,
            origin: meta.origin,
            category: meta.category,
        };
        self.entries.insert(0, entry.clone());
        Ok(entry)
    }

    fn session_files(&self, id: u64) -> (PathBuf, PathBuf) {
        (
            self.root.join(format!("shot_{id}_raw.png")),
            self.root.join(format!("shot_{id}.anno")),
        )
    }

    fn remove_entry_files(&self, entry: &HistoryEntry) {
        let _ = fs::remove_file(&entry.path);
        let (raw_path, anno_path) = self.session_files(entry.id);
        let _ = fs::remove_file(raw_path);
        let _ = fs::remove_file(anno_path);
    }

    fn write_session_files(&self, id: u64, session: &HistorySession) -> std::io::Result<()> {
        let (raw_path, anno_path) = self.session_files(id);
        let raw_bytes = session
            .raw_frame
            .encode_png()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        fs::write(&raw_path, raw_bytes)?;
        let anno_src = encode_annotations(&session.annotations, session.next_step);
        fs::write(&anno_path, anno_src)?;
        Ok(())
    }

    /// 读取历史可编辑会话：缺少原始帧或解码失败返回 `None`；
    /// 标注文件缺失或损坏时降级为空标注（`next_step = 0`），仍保留原始帧。
    pub fn load_session(&self, entry: &HistoryEntry) -> Option<HistorySession> {
        if !entry.has_session {
            return None;
        }
        let (raw_path, anno_path) = self.session_files(entry.id);
        let raw_bytes = fs::read(raw_path).ok()?;
        let raw_frame = CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &raw_bytes)?;
        let anno_src = fs::read_to_string(anno_path).unwrap_or_default();
        let decoded = decode_annotations(&anno_src);
        Some(HistorySession {
            raw_frame,
            annotations: decoded.annotations,
            next_step: decoded.next_step,
        })
    }

    /// 按策略清理现有记录（年龄 → 条数 → 磁盘总量），有删除时更新索引。
    #[allow(dead_code)]
    pub fn prune(&mut self, policy: &HistoryPolicy) {
        self.sync_external();
        self.prune_at(policy, unix_now_secs());
    }

    #[allow(dead_code)]
    fn prune_at(&mut self, policy: &HistoryPolicy, now: u64) {
        if self.prune_inner(policy, now) {
            self.save_index();
        }
    }

    fn prune_inner(&mut self, policy: &HistoryPolicy, now: u64) -> bool {
        let mut changed = false;

        // 1. 按保留天数清理；max_age_days == 0 表示不限，timestamp == cutoff 仍保留。
        if policy.max_age_days > 0 {
            let cutoff = now.saturating_sub(u64::from(policy.max_age_days) * 86_400);
            let mut idx = 0;
            while idx < self.entries.len() {
                if self.entries[idx].timestamp < cutoff {
                    let removed = self.entries.remove(idx);
                    self.remove_entry_files(&removed);
                    changed = true;
                } else {
                    idx += 1;
                }
            }
        }

        // 2. 按条数清理，保持现有最少 5 条限制。
        let max_keep = policy.max_entries.max(5);
        while self.entries.len() > max_keep {
            if let Some(old) = self.entries.pop() {
                self.remove_entry_files(&old);
                changed = true;
            }
        }

        // 3. 按磁盘总量清理；max_disk_bytes == 0 表示不限。从最新到最旧累加，
        //    超出上限时删除更旧条目，但始终至少保留最新一条。
        if policy.max_disk_bytes > 0 && !self.entries.is_empty() {
            let mut used: u64 = 0;
            let mut keep = 0usize;
            for (idx, entry) in self.entries.iter().enumerate() {
                let size = fs::metadata(&entry.path).map(|m| m.len()).unwrap_or(0);
                let next = used.saturating_add(size);
                if idx == 0 || next <= policy.max_disk_bytes {
                    used = next;
                    keep += 1;
                } else {
                    break;
                }
            }
            while self.entries.len() > keep {
                if let Some(old) = self.entries.pop() {
                    self.remove_entry_files(&old);
                    changed = true;
                }
            }
        }

        changed
    }

    #[allow(dead_code)]
    pub fn delete(&mut self, id: u64) {
        let _ = self.delete_many(&[id]);
    }

    /// 批量按 id 删除记录及其成品 PNG、原始帧与标注文件，返回实际删除条数。
    pub fn delete_many(&mut self, ids: &[u64]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        self.sync_external();
        let id_set: BTreeSet<u64> = ids.iter().copied().collect();
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if id_set.contains(&self.entries[idx].id) {
                removed.push(self.entries.remove(idx));
            } else {
                idx += 1;
            }
        }
        for entry in &removed {
            self.remove_entry_files(entry);
        }
        if !removed.is_empty() {
            self.save_index();
        }
        removed.len()
    }

    pub fn clear(&mut self) {
        self.sync_external();
        let entries = std::mem::take(&mut self.entries);
        for e in entries {
            self.remove_entry_files(&e);
        }
        self.save_index();
    }

    /// 从历史 PNG 解码还原为 BGRA `CapturedFrame`（用于一键重新贴图/复制）。
    pub fn load_frame(path: &Path) -> Option<CapturedFrame> {
        let bytes = fs::read(path).ok()?;
        CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &bytes)
    }
}

/// 长截图结果归档：分类「长图」、kind「长图」、不保留可编辑会话。
///
/// `config.history_enabled` 为 false 时直接返回 `None`；`origin` 为长截图选区左上角屏幕坐标
/// （供历史「原位贴图」使用），未知时传 `None`。
pub fn archive_long_stitch_result(
    store: &mut HistoryStore,
    config: &AppConfig,
    frame: &CapturedFrame,
    origin: Option<PhysicalPoint>,
) -> Option<HistoryEntry> {
    if !config.history_enabled {
        return None;
    }
    let policy = history_policy_from_config(config);
    let meta = HistoryRecordMeta::new(HistoryCategory::LongStitch, origin);
    match store.record_frame_with_meta(frame, "长图", &policy, meta, None) {
        Ok(entry) => Some(entry),
        Err(err) => {
            warn!("failed to archive long stitch: {err}");
            None
        }
    }
}

/// 用默认历史仓库归档长截图结果并刷新已打开的历史窗口。
pub fn archive_long_stitch_to_default(
    frame: &CapturedFrame,
    origin: Option<PhysicalPoint>,
) -> Option<HistoryEntry> {
    let config = AppConfig::load();
    if !config.history_enabled {
        return None;
    }
    let mut store = HistoryStore::open_default();
    let entry = archive_long_stitch_result(&mut store, &config, frame, origin)?;
    crate::history_ui::refresh_if_open();
    Some(entry)
}

/// 图片编辑结果归档：分类「图片编辑」、kind「图片编辑」。
///
/// - `config.history_enabled == false` 时返回 `None`；
/// - `config.history_mode == "full"` 且提供 `raw_frame` 时一并保存原始帧与标注会话（raw 归一化到
///   本地原点 `(0, 0)`），供历史「继续编辑」恢复；否则只保存成品帧。
/// - `origin` 为成品原始位置（屏幕坐标），未知传 `None`。
#[allow(clippy::too_many_arguments)]
pub fn archive_editor_result(
    store: &mut HistoryStore,
    config: &AppConfig,
    result: &CapturedFrame,
    raw_frame: Option<&CapturedFrame>,
    annotations: &[Annotation],
    next_step: u32,
    origin: Option<PhysicalPoint>,
) -> Option<HistoryEntry> {
    if !config.history_enabled {
        return None;
    }
    let policy = history_policy_from_config(config);
    let session = if config.history_mode == "full" {
        raw_frame.map(|raw| {
            let mut raw = raw.clone();
            raw.bounds = PhysicalRect::new(0, 0, raw.bounds.width, raw.bounds.height);
            HistorySession {
                raw_frame: raw,
                annotations: annotations.to_vec(),
                next_step,
            }
        })
    } else {
        None
    };
    let meta = HistoryRecordMeta::new(HistoryCategory::ImageEdit, origin);
    match store.record_frame_with_meta(result, "图片编辑", &policy, meta, session) {
        Ok(entry) => Some(entry),
        Err(err) => {
            warn!("failed to archive editor result: {err}");
            None
        }
    }
}

/// 用默认历史仓库归档图片编辑结果并刷新已打开的历史窗口。
///
/// 供没有 `HistoryStore` 引用的调用点（如图片编辑器保存/复制成功后）使用；
/// 若调用方持有应用主 `HistoryStore`，优先传引用走 [`archive_editor_result`]。
pub fn archive_editor_result_to_default(
    result: &CapturedFrame,
    raw_frame: Option<&CapturedFrame>,
    annotations: &[Annotation],
    next_step: u32,
    origin: Option<PhysicalPoint>,
) -> Option<HistoryEntry> {
    let config = AppConfig::load();
    if !config.history_enabled {
        return None;
    }
    let mut store = HistoryStore::open_default();
    let entry = archive_editor_result(
        &mut store,
        &config,
        result,
        raw_frame,
        annotations,
        next_step,
        origin,
    )?;
    crate::history_ui::refresh_if_open();
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pureshot_core::PhysicalRect;

    #[test]
    fn history_record_trim_and_reload_frame() {
        let dir = std::env::temp_dir().join(format!(
            "pureshot_hist_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut store = HistoryStore::open(dir.clone());
        let frame = CapturedFrame::new(
            PhysicalRect::new(0, 0, 8, 6),
            [0x44, 0x88, 0xCC, 0xFF].repeat(48),
        )
        .unwrap();

        let entry = store.record_frame(&frame, "复制", 5).unwrap();
        assert_eq!(store.entries().len(), 1);
        let decoded = HistoryStore::load_frame(&entry.path).unwrap();
        assert_eq!(decoded.width(), 8);
        assert_eq!(decoded.height(), 6);
        assert_eq!(&decoded.bgra[..4], &[0x44, 0x88, 0xCC, 0xFF]);

        store.clear();
        assert!(store.entries().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    fn temp_history_dir(tag: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp")
            .join(format!(
                "pureshot_history_test_{tag}_{}_{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_frame() -> CapturedFrame {
        CapturedFrame::new(
            PhysicalRect::new(0, 0, 8, 6),
            [0x44, 0x88, 0xCC, 0xFF].repeat(48),
        )
        .unwrap()
    }

    /// 按最新到最旧的顺序追加一条测试记录（文件内容为指定字节数的占位数据）。
    fn add_entry(store: &mut HistoryStore, id: u64, timestamp: u64, file_bytes: usize) -> PathBuf {
        let path = store.root.join(format!("shot_{id}.png"));
        fs::write(&path, vec![0u8; file_bytes]).unwrap();
        store.entries.push(HistoryEntry {
            id,
            timestamp,
            width: 8,
            height: 6,
            kind: "测试".to_string(),
            path: path.clone(),
            has_session: false,
            origin: None,
            category: HistoryCategory::Capture,
        });
        path
    }

    #[test]
    fn prune_age_cutoff_keeps_boundary_and_drops_older() {
        let dir = temp_history_dir("age_cutoff");
        let mut store = HistoryStore::open(dir.clone());
        let now = 1_700_000_000u64;
        let cutoff = now - 7 * 86_400;
        let keep_newest = add_entry(&mut store, 1, cutoff + 10, 32);
        let keep_boundary = add_entry(&mut store, 2, cutoff, 32);
        let drop_just_older = add_entry(&mut store, 3, cutoff - 1, 32);
        let drop_old = add_entry(&mut store, 4, now - 30 * 86_400, 32);
        let policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 7,
            max_disk_bytes: 0,
        };

        store.prune_at(&policy, now);
        let ids: Vec<u64> = store.entries().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert!(keep_newest.is_file());
        assert!(keep_boundary.is_file());
        assert!(!drop_just_older.exists());
        assert!(!drop_old.exists());

        let reloaded = HistoryStore::open(dir.clone());
        assert_eq!(
            reloaded.entries().iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_age_keeps_today_and_deletes_older_than_limit() {
        let dir = temp_history_dir("age_now");
        let mut store = HistoryStore::open(dir.clone());
        let now = unix_now_secs();
        let today = add_entry(&mut store, 1, now.saturating_sub(3_600), 32);
        let old = add_entry(&mut store, 2, now.saturating_sub(2 * 86_400), 32);
        let policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 1,
            max_disk_bytes: 0,
        };

        store.prune(&policy);
        let ids: Vec<u64> = store.entries().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1]);
        assert!(today.is_file());
        assert!(!old.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_disk_limit_drops_oldest_entries() {
        let dir = temp_history_dir("disk_drop");
        let mut store = HistoryStore::open(dir.clone());
        let now = 1_700_000_000u64;
        let newest = add_entry(&mut store, 1, now, 100);
        let second = add_entry(&mut store, 2, now - 1, 100);
        let third = add_entry(&mut store, 3, now - 2, 100);
        let oldest = add_entry(&mut store, 4, now - 3, 100);
        let policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 0,
            max_disk_bytes: 250,
        };

        store.prune_at(&policy, now);
        let ids: Vec<u64> = store.entries().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert!(newest.is_file());
        assert!(second.is_file());
        assert!(!third.exists());
        assert!(!oldest.exists());

        let reloaded = HistoryStore::open(dir.clone());
        assert_eq!(
            reloaded.entries().iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_disk_limit_always_keeps_newest_entry() {
        let dir = temp_history_dir("disk_newest");
        let mut store = HistoryStore::open(dir.clone());
        let now = 1_700_000_000u64;
        let newest = add_entry(&mut store, 1, now, 500);
        let older = add_entry(&mut store, 2, now - 1, 10);
        let policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 0,
            max_disk_bytes: 100,
        };

        store.prune_at(&policy, now);
        assert_eq!(store.entries().len(), 1);
        assert_eq!(store.entries()[0].id, 1);
        assert!(newest.is_file());
        assert!(!older.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_entry_count_caps_and_keeps_minimum_five() {
        let dir = temp_history_dir("count");
        let mut store = HistoryStore::open(dir.clone());
        let now = 1_700_000_000u64;
        let paths: Vec<PathBuf> = (0..8)
            .map(|i| add_entry(&mut store, i as u64 + 1, now - i as u64, 32))
            .collect();

        let policy = HistoryPolicy {
            max_entries: 6,
            max_age_days: 0,
            max_disk_bytes: 0,
        };
        store.prune_at(&policy, now);
        let ids: Vec<u64> = store.entries().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6]);
        assert!(!paths[6].exists());
        assert!(!paths[7].exists());

        let min_policy = HistoryPolicy {
            max_entries: 2,
            max_age_days: 0,
            max_disk_bytes: 0,
        };
        store.prune_at(&min_policy, now);
        let ids: Vec<u64> = store.entries().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
        assert!(!paths[5].exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_zero_age_and_disk_limits_are_unlimited() {
        let dir = temp_history_dir("unlimited");
        let mut store = HistoryStore::open(dir.clone());
        let now = 1_700_000_000u64;
        let paths: Vec<PathBuf> = (0..6)
            .map(|i| add_entry(&mut store, i as u64 + 1, 1, 1024))
            .collect();
        let policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 0,
            max_disk_bytes: 0,
        };

        store.prune_at(&policy, now);
        assert_eq!(store.entries().len(), 6);
        assert!(paths.iter().all(|p| p.is_file()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_missing_files_do_not_panic() {
        let dir = temp_history_dir("missing");
        let mut store = HistoryStore::open(dir.clone());
        let now = 1_700_000_000u64;
        let real = add_entry(&mut store, 1, now, 40);
        let missing = store.root.join("shot_missing.png");
        store.entries.push(HistoryEntry {
            id: 2,
            timestamp: now - 2 * 86_400,
            width: 8,
            height: 6,
            kind: "测试".to_string(),
            path: missing.clone(),
            has_session: false,
            origin: None,
            category: HistoryCategory::Capture,
        });

        // 磁盘统计时缺失文件按 0 计，不 panic，也不会被误删。
        let disk_policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 0,
            max_disk_bytes: 40,
        };
        store.prune_at(&disk_policy, now);
        assert_eq!(store.entries().len(), 2);
        assert!(real.is_file());

        // 年龄清理删除条目时忽略删文件失败。
        let age_policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 1,
            max_disk_bytes: 0,
        };
        store.prune_at(&age_policy, now);
        let ids: Vec<u64> = store.entries().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1]);
        assert!(!missing.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn record_frame_with_policy_writes_prunes_and_saves_index() {
        let dir = temp_history_dir("record_policy");
        let mut store = HistoryStore::open(dir.clone());
        let now = unix_now_secs();
        let old_paths: Vec<PathBuf> = (0..5)
            .map(|i| add_entry(&mut store, 100 + i, now - 100 - i, 16))
            .collect();
        store.save_index();

        let frame = test_frame();
        let policy = HistoryPolicy {
            max_entries: 5,
            max_age_days: 0,
            max_disk_bytes: 0,
        };
        let entry = store
            .record_frame_with_policy(&frame, "保存", &policy)
            .unwrap();

        assert_eq!(store.entries().len(), 5);
        assert_eq!(store.entries()[0].id, entry.id);
        assert_eq!(store.entries()[0].kind, "保存");
        assert!(entry.path.is_file());
        assert!(!old_paths[4].exists());
        let decoded = HistoryStore::load_frame(&entry.path).unwrap();
        assert_eq!(decoded.width(), 8);
        assert_eq!(decoded.height(), 6);

        let reloaded = HistoryStore::open(dir.clone());
        assert_eq!(reloaded.entries().len(), 5);
        assert_eq!(reloaded.entries()[0].id, entry.id);
        let _ = fs::remove_dir_all(dir);
    }

    use crate::canvas::{Annotation, ArrowStyle, LineStyle, ShapeKind, StepFormat};
    use pureshot_core::Rgba;

    fn sample_annotations() -> Vec<Annotation> {
        vec![
            Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(2, 3, 10, 12),
                color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
                thickness: 2.0,
                line_style: LineStyle::Solid,
                filled: false,
                corner_radius: 0.0,
            },
            Annotation::Arrow {
                start: PhysicalPoint::new(1, 2),
                end: PhysicalPoint::new(5, 6),
                control: Some(PhysicalPoint::new(3, 1)),
                color: Rgba::new(0x11, 0x22, 0x33, 0xFF),
                thickness: 1.5,
                style: ArrowStyle::OpenSingle,
            },
            Annotation::Text {
                pos: PhysicalPoint::new(4, 5),
                text: "继续编辑".into(),
                color: Rgba::new(0xFF, 0x00, 0x00, 0xFF),
                font_size: 16,
                bold: true,
                italic: false,
                outline: false,
                background: None,
                underline: false,
            },
            Annotation::Step {
                center: PhysicalPoint::new(7, 8),
                number: 1,
                format: StepFormat::Arabic,
                color: Rgba::new(0, 0, 0, 255),
                size: 24,
            },
            Annotation::Watermark {
                text: "仅内部使用".into(),
                color: Rgba::new(0x88, 0x90, 0x9E, 0xFF),
                font_size: 20,
                opacity: 30,
                angle_deg: -45,
                spacing: 100,
                offset_x: 2,
                offset_y: 3,
            },
        ]
    }

    fn open_policy() -> HistoryPolicy {
        HistoryPolicy {
            max_entries: 50,
            max_age_days: 0,
            max_disk_bytes: 0,
        }
    }

    #[test]
    fn index_reads_legacy_six_columns_and_writes_ten_columns() {
        let dir = temp_history_dir("index_cols");
        let now = 1_700_000_000u64;
        let path = dir.join("shot_1.png");
        fs::write(&path, b"legacy").unwrap();
        let legacy = format!("1\t{now}\t8\t6\t复制\t{}\n", path.display());
        fs::write(dir.join("index.tsv"), legacy).unwrap();

        let mut store = HistoryStore::open(dir.clone());
        assert_eq!(store.entries().len(), 1);
        assert_eq!(store.entries()[0].id, 1);
        assert!(!store.entries()[0].has_session);
        assert_eq!(store.entries()[0].origin, None);
        assert_eq!(store.entries()[0].category, HistoryCategory::Capture);

        store.save_index();
        let written = fs::read_to_string(dir.join("index.tsv")).unwrap();
        let line = written.lines().next().expect("index line");
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 10);
        assert_eq!(cols[6], "0");
        // 旧记录无原点：第 8、9 列留空；第 10 列写出推断分类。
        assert_eq!(cols[7], "");
        assert_eq!(cols[8], "");
        assert_eq!(cols[9], "capture");

        store.entries[0].has_session = true;
        store.entries[0].origin = Some(PhysicalPoint::new(-120, 45));
        store.entries[0].category = HistoryCategory::LongStitch;
        store.save_index();
        let reloaded = HistoryStore::open(dir.clone());
        assert_eq!(reloaded.entries().len(), 1);
        assert!(reloaded.entries()[0].has_session);
        assert_eq!(
            reloaded.entries()[0].origin,
            Some(PhysicalPoint::new(-120, 45))
        );
        assert_eq!(reloaded.entries()[0].category, HistoryCategory::LongStitch);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_seven_column_index_infers_category_from_kind_and_has_no_origin() {
        let dir = temp_history_dir("index_legacy7");
        let now = 1_700_000_000u64;
        let mut lines = String::new();
        for (id, kind) in [(1u64, "保存"), (2, "长图"), (3, "图片编辑")] {
            let path = dir.join(format!("shot_{id}.png"));
            fs::write(&path, b"legacy").unwrap();
            lines.push_str(&format!(
                "{id}\t{now}\t8\t6\t{kind}\t{}\t0\n",
                path.display()
            ));
        }
        fs::write(dir.join("index.tsv"), lines).unwrap();

        let store = HistoryStore::open(dir.clone());
        let cats: Vec<HistoryCategory> = store.entries().iter().map(|e| e.category).collect();
        assert_eq!(
            cats,
            vec![
                HistoryCategory::Capture,
                HistoryCategory::LongStitch,
                HistoryCategory::ImageEdit
            ]
        );
        assert!(store.entries().iter().all(|e| e.origin.is_none()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn record_meta_roundtrips_origin_and_category_through_reload() {
        let dir = temp_history_dir("meta_roundtrip");
        let mut store = HistoryStore::open(dir.clone());
        let frame = test_frame();
        let entry = store
            .record_frame_with_meta(
                &frame,
                "长图",
                &open_policy(),
                HistoryRecordMeta::new(
                    HistoryCategory::LongStitch,
                    Some(PhysicalPoint::new(-1920, 108)),
                ),
                None,
            )
            .unwrap();
        assert_eq!(entry.category, HistoryCategory::LongStitch);
        assert_eq!(entry.origin, Some(PhysicalPoint::new(-1920, 108)));

        // 普通入口自动记录截图 bounds 原点并推断分类。
        let mut screen_frame = test_frame();
        screen_frame.bounds = PhysicalRect::new(300, 200, 8, 6);
        let capture = store
            .record_frame_with_policy(&screen_frame, "复制", &open_policy())
            .unwrap();
        assert_eq!(capture.category, HistoryCategory::Capture);
        assert_eq!(capture.origin, Some(PhysicalPoint::new(300, 200)));

        let reloaded = HistoryStore::open(dir.clone());
        assert_eq!(reloaded.entries().len(), 2);
        assert_eq!(reloaded.entries()[0].id, capture.id);
        assert_eq!(
            reloaded.entries()[0].origin,
            Some(PhysicalPoint::new(300, 200))
        );
        assert_eq!(reloaded.entries()[1].id, entry.id);
        assert_eq!(
            reloaded.entries()[1].origin,
            Some(PhysicalPoint::new(-1920, 108))
        );
        assert_eq!(reloaded.entries()[1].category, HistoryCategory::LongStitch);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn archive_editor_result_respects_switch_mode_and_session() {
        let dir = temp_history_dir("archive_editor");
        let mut store = HistoryStore::open(dir.clone());
        let result = test_frame();
        let raw =
            CapturedFrame::new(PhysicalRect::new(0, 0, 4, 3), [7, 8, 9, 255].repeat(12)).unwrap();
        let annotations = sample_annotations();

        let mut cfg = AppConfig {
            history_enabled: false,
            ..AppConfig::default()
        };
        assert!(archive_editor_result(
            &mut store,
            &cfg,
            &result,
            Some(&raw),
            &annotations,
            3,
            Some(PhysicalPoint::new(10, 20)),
        )
        .is_none());
        assert!(store.entries().is_empty());

        // results 模式：只保存成品，不保存会话。
        cfg.history_enabled = true;
        cfg.history_mode = "results".into();
        let entry =
            archive_editor_result(&mut store, &cfg, &result, Some(&raw), &annotations, 3, None)
                .expect("editor result archived");
        assert_eq!(entry.kind, "图片编辑");
        assert_eq!(entry.category, HistoryCategory::ImageEdit);
        assert_eq!(entry.origin, None);
        assert!(!entry.has_session);
        assert!(store.load_session(&entry).is_none());

        // full 模式：同时保存 raw 会话与标注，raw 原点归一化到 (0, 0)。
        cfg.history_mode = "full".into();
        let full = archive_editor_result(
            &mut store,
            &cfg,
            &result,
            Some(&raw),
            &annotations,
            5,
            Some(PhysicalPoint::new(40, 50)),
        )
        .expect("editor result archived with session");
        assert!(full.has_session);
        assert_eq!(full.origin, Some(PhysicalPoint::new(40, 50)));
        let session = store.load_session(&full).expect("session loads");
        assert_eq!(session.raw_frame.bounds, PhysicalRect::new(0, 0, 4, 3));
        assert_eq!(session.annotations, annotations);
        assert_eq!(session.next_step, 5);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn archive_long_stitch_result_records_long_category_and_respects_enabled() {
        let dir = temp_history_dir("archive_stitch");
        let mut store = HistoryStore::open(dir.clone());
        let frame = test_frame();
        let mut cfg = AppConfig {
            history_enabled: false,
            ..AppConfig::default()
        };
        assert!(archive_long_stitch_result(&mut store, &cfg, &frame, None).is_none());
        assert!(store.entries().is_empty());

        cfg.history_enabled = true;
        let entry =
            archive_long_stitch_result(&mut store, &cfg, &frame, Some(PhysicalPoint::new(12, 34)))
                .expect("long stitch archived");
        assert_eq!(entry.kind, "长图");
        assert_eq!(entry.category, HistoryCategory::LongStitch);
        assert_eq!(entry.origin, Some(PhysicalPoint::new(12, 34)));
        assert!(!entry.has_session);
        assert_eq!(
            HistoryFilter::LongStitch.count(store.entries()),
            1,
            "filter should count long stitch entries"
        );
        assert_eq!(HistoryFilter::Capture.count(store.entries()), 0);
        assert_eq!(HistoryFilter::All.count(store.entries()), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_store_merges_external_archive_before_recording() {
        let dir = temp_history_dir("merge_external");
        let mut main_store = HistoryStore::open(dir.clone());
        main_store
            .record_frame_with_policy(&test_frame(), "保存", &open_policy())
            .unwrap();

        // 模拟长截图/编辑器通过另一个默认仓库实例写入。
        let mut external = HistoryStore::open(dir.clone());
        external
            .record_frame_with_meta(
                &test_frame(),
                "长图",
                &open_policy(),
                HistoryRecordMeta::new(HistoryCategory::LongStitch, None),
                None,
            )
            .unwrap();

        // 主仓库内存中仍是旧列表，下一次写入前应自动合并外部新增记录，不覆盖丢失。
        main_store
            .record_frame_with_policy(&test_frame(), "复制", &open_policy())
            .unwrap();
        let reloaded = HistoryStore::open(dir.clone());
        assert_eq!(reloaded.entries().len(), 3);
        let kinds: Vec<&str> = reloaded.entries().iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, vec!["复制", "长图", "保存"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn record_frame_with_session_writes_raw_and_anno_and_reloads_has_session() {
        let dir = temp_history_dir("session_roundtrip");
        let mut store = HistoryStore::open(dir.clone());
        let frame = test_frame();
        let raw = CapturedFrame::new(
            PhysicalRect::new(0, 0, 4, 3),
            [0x10, 0x20, 0x30, 0xFF].repeat(12),
        )
        .unwrap();
        let annotations = sample_annotations();
        let entry = store
            .record_frame_with_session(
                &frame,
                "复制",
                &open_policy(),
                Some(HistorySession {
                    raw_frame: raw.clone(),
                    annotations: annotations.clone(),
                    next_step: 7,
                }),
            )
            .unwrap();

        assert!(entry.has_session);
        assert!(store.entries()[0].has_session);
        let (raw_path, anno_path) = store.session_files(entry.id);
        assert!(raw_path.is_file());
        assert!(anno_path.is_file());

        let reloaded = HistoryStore::open(dir.clone());
        assert_eq!(reloaded.entries().len(), 1);
        let reloaded_entry = &reloaded.entries()[0];
        assert_eq!(reloaded_entry.id, entry.id);
        assert!(reloaded_entry.has_session);

        let session = reloaded
            .load_session(reloaded_entry)
            .expect("session should load");
        assert_eq!(session.raw_frame.width(), 4);
        assert_eq!(session.raw_frame.height(), 3);
        assert_eq!(session.raw_frame.bgra, raw.bgra);
        assert_eq!(session.annotations, annotations);
        assert_eq!(session.next_step, 7);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn record_without_session_marks_has_session_false() {
        let dir = temp_history_dir("no_session");
        let mut store = HistoryStore::open(dir.clone());
        let frame = test_frame();
        let entry = store
            .record_frame_with_policy(&frame, "保存", &open_policy())
            .unwrap();
        assert!(!entry.has_session);
        assert!(!store.entries()[0].has_session);
        assert!(store.load_session(&entry).is_none());
        let (raw_path, anno_path) = store.session_files(entry.id);
        assert!(!raw_path.exists());
        assert!(!anno_path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn load_session_missing_raw_returns_none_and_bad_or_missing_anno_degrades() {
        let dir = temp_history_dir("session_degrade");
        let mut store = HistoryStore::open(dir.clone());
        let frame = test_frame();
        let raw =
            CapturedFrame::new(PhysicalRect::new(0, 0, 4, 3), [1, 2, 3, 255].repeat(12)).unwrap();
        let entry = store
            .record_frame_with_session(
                &frame,
                "保存",
                &open_policy(),
                Some(HistorySession {
                    raw_frame: raw.clone(),
                    annotations: sample_annotations(),
                    next_step: 4,
                }),
            )
            .unwrap();
        let (raw_path, anno_path) = store.session_files(entry.id);

        // 缺少原始帧：整体返回 None。
        fs::remove_file(&raw_path).unwrap();
        assert!(store.load_session(&entry).is_none());

        // 原始帧存在但标注文件损坏：降级为空标注，raw 仍可读取。
        fs::write(&raw_path, raw.encode_png().unwrap()).unwrap();
        fs::write(&anno_path, "garbage\n").unwrap();
        let degraded = store.load_session(&entry).expect("raw still loads");
        assert!(degraded.annotations.is_empty());
        assert_eq!(degraded.next_step, 0);
        assert_eq!(degraded.raw_frame.bgra, raw.bgra);

        // 缺少标注文件：同样降级为空标注。
        fs::remove_file(&anno_path).unwrap();
        let missing_anno = store
            .load_session(&entry)
            .expect("missing anno degrades to empty");
        assert!(missing_anno.annotations.is_empty());
        assert_eq!(missing_anno.next_step, 0);

        // 旧记录 has_session=false：返回 None。
        fs::write(&anno_path, encode_annotations(&sample_annotations(), 2)).unwrap();
        let mut old_entry = entry.clone();
        old_entry.has_session = false;
        assert!(store.load_session(&old_entry).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn delete_clear_and_prune_remove_raw_and_anno_files() {
        let dir = temp_history_dir("session_cleanup");
        let mut store = HistoryStore::open(dir.clone());
        let frame = test_frame();
        let raw =
            CapturedFrame::new(PhysicalRect::new(0, 0, 4, 3), [9, 8, 7, 255].repeat(12)).unwrap();
        let session = || HistorySession {
            raw_frame: raw.clone(),
            annotations: sample_annotations(),
            next_step: 1,
        };

        // delete 删除成品 PNG、raw 与 anno。
        let e1 = store
            .record_frame_with_session(&frame, "a", &open_policy(), Some(session()))
            .unwrap();
        let (raw1, anno1) = store.session_files(e1.id);
        assert!(raw1.is_file() && anno1.is_file());
        store.delete(e1.id);
        assert!(!e1.path.exists());
        assert!(!raw1.exists());
        assert!(!anno1.exists());

        // prune（年龄）删除旧记录时同步删除 raw 与 anno。
        let old_path = store.root.join("shot_42.png");
        let (raw_old, anno_old) = store.session_files(42);
        fs::write(&old_path, b"old").unwrap();
        fs::write(&raw_old, b"raw").unwrap();
        fs::write(&anno_old, b"anno").unwrap();
        store.entries.push(HistoryEntry {
            id: 42,
            timestamp: 1,
            width: 8,
            height: 6,
            kind: "old".into(),
            path: old_path.clone(),
            has_session: true,
            origin: None,
            category: HistoryCategory::Capture,
        });
        let age_policy = HistoryPolicy {
            max_entries: 50,
            max_age_days: 7,
            max_disk_bytes: 0,
        };
        store.prune_at(&age_policy, unix_now_secs());
        assert!(!old_path.exists());
        assert!(!raw_old.exists());
        assert!(!anno_old.exists());

        // clear 删除剩余记录的 raw 与 anno。
        let e2 = store
            .record_frame_with_session(&frame, "b", &open_policy(), Some(session()))
            .unwrap();
        let (raw2, anno2) = store.session_files(e2.id);
        assert!(raw2.is_file() && anno2.is_file());
        store.clear();
        assert!(!e2.path.exists());
        assert!(!raw2.exists());
        assert!(!anno2.exists());
        let _ = fs::remove_dir_all(dir);
    }
}
