//! 内容目录的后台扫描。
//!
//! 模组页要在「点开的瞬间就有列表」，同时又要补上 mod 名、中文名、上游项目和图标。
//! 这里把三件事放进后台线程按顺序做完，界面线程只负责把结果吸收进 maps：
//!
//! 1. 扫 jar：元数据（id / 名称 / 版本）+ 中文名 + jar 自带图标，全部落盘缓存；
//! 2. 识别上游项目：按 sha1 / 指纹问 Modrinth、CurseForge；
//! 3. 图标：走磁盘缓存，缺了才联网，最后退回 jar 自带的图。
//!
//! 每个阶段都通过 channel 把结果实时推给界面，所以列表是「边跑边补」的。

use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use super::theme;
use crate::core::identify::{self, IconImage, Identity};
use crate::core::mods;

/// 内容目录里的一项（文件或子目录）。
#[derive(Clone)]
pub struct Entry {
    pub name: String,
    /// 去掉 `.disabled` 的稳定键：启停改名后不变，选中和批量操作都按它记账。
    pub key: String,
    pub is_dir: bool,
    /// 文件名没带 `.disabled` 就是启用状态。
    pub enabled: bool,
    pub size: u64,
}

/// jar 内的元数据：(mod id, 主名称, 版本, 英文原名)。
///
/// 主名称优先用中文名；有中文名时英文原名单独带出来，界面用灰色小字显示。
pub type Meta = (String, String, String, Option<String>);

/// 元数据缓存：`文件名|大小|mtime → (id, 名称, 版本, 中文名)`。
type CachedMeta = (String, String, String, Option<String>);

/// 一个 jar 的处理结果：文件信息、新学到的缓存条目、已经用上图标的名字。
type SliceResult = (
    Vec<(String, PathBuf, String)>,
    Vec<(String, CachedMeta)>,
    HashSet<String>,
);

/// 界面每帧最多上传多少张纹理，避免一次把整页图标都塞进一帧。
const ICON_BUDGET: usize = 8;

/// 一批后台扫描的接收端与进度。
struct Batch {
    meta_rx: Receiver<(String, Option<Meta>)>,
    source_rx: Receiver<(String, Identity)>,
    icon_rx: Receiver<(String, IconImage)>,
    meta_done: bool,
    source_done: bool,
    icon_done: bool,
}

impl Batch {
    fn finished(&self) -> bool {
        self.meta_done && self.source_done && self.icon_done
    }

    /// 没有后台任务的空批次：所有通道直接断开，第一次 poll 之前就算完成。
    fn inert() -> Self {
        let (meta_tx, meta_rx) = std::sync::mpsc::channel();
        let (source_tx, source_rx) = std::sync::mpsc::channel();
        let (icon_tx, icon_rx) = std::sync::mpsc::channel();
        drop(meta_tx);
        drop(source_tx);
        drop(icon_tx);
        Self {
            meta_rx,
            source_rx,
            icon_rx,
            meta_done: true,
            source_done: true,
            icon_done: true,
        }
    }
}

/// 一次扫描的结果与进度。
pub struct Scan {
    pub entries: Vec<Entry>,
    pub meta: HashMap<String, Meta>,
    pub source: HashMap<String, Identity>,
    pub icons: HashMap<String, Option<egui::TextureHandle>>,
    /// 初始批次。后续新冒出来的文件各自起一批，结果并进同一份 maps。
    batch: Batch,
    extra: Vec<Batch>,
}

impl Default for Scan {
    fn default() -> Self {
        Self::empty(Vec::new())
    }
}

impl Scan {
    /// 文件改名（启用/禁用）后就地更新，不重建整个扫描——列表不闪烁、元数据和图标不丢。
    pub fn rename_entry(&mut self, old_name: &str, new_name: &str, enabled: bool) {
        // 改名可能顶掉同名文件（例如目录里本来就有一份 .disabled 副本）。
        self.meta.remove(new_name);
        self.source.remove(new_name);
        self.icons.remove(new_name);
        self.entries
            .retain(|entry| entry.name != new_name || entry.name == old_name);
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.name == old_name) {
            entry.name = new_name.to_owned();
            entry.key = new_name.to_owned();
            entry.enabled = enabled;
        }
        if let Some(value) = self.meta.remove(old_name) {
            self.meta.insert(new_name.to_owned(), value);
        }
        if let Some(value) = self.source.remove(old_name) {
            self.source.insert(new_name.to_owned(), value);
        }
        if let Some(value) = self.icons.remove(old_name) {
            self.icons.insert(new_name.to_owned(), value);
        }
    }

    /// 文件删掉后就地移除，不重建整个扫描。
    pub fn remove_entry(&mut self, name: &str) {
        self.entries.retain(|entry| entry.name != name);
        self.meta.remove(name);
        self.source.remove(name);
        self.icons.remove(name);
    }

    /// 只有目录项、没有后台任务的扫描结果（非模组目录用）。
    pub fn empty(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            meta: HashMap::new(),
            source: HashMap::new(),
            icons: HashMap::new(),
            batch: Batch::inert(),
            extra: Vec::new(),
        }
    }

    /// 还等着图标的模组数（界面用它决定要不要继续重绘）。
    pub fn pending_icons(&self) -> usize {
        if self.batch.icon_done && self.extra.iter().all(|batch| batch.icon_done) {
            0
        } else {
            self.entries
                .iter()
                .filter(|entry| !entry.is_dir && !self.icons.contains_key(&entry.name))
                .count()
        }
    }

    /// 吸收后台结果；有东西在路上就排下一帧。
    pub fn poll(&mut self, ctx: &egui::Context) {
        let Scan {
            batch,
            extra,
            meta,
            source,
            icons,
            ..
        } = self;
        absorb_batch(batch, meta, source, icons, ctx);
        for each in extra.iter_mut() {
            absorb_batch(each, meta, source, icons, ctx);
        }
        extra.retain(|each| !each.finished());
        if !batch.finished() || !extra.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(32));
        }
    }

    /// 只给新冒出来的文件补元数据/来源/图标；已有条目和它们的缓存原样保留。
    pub fn scan_more(
        &mut self,
        ctx: egui::Context,
        cache_dir: PathBuf,
        dir: PathBuf,
        entries: Vec<Entry>,
    ) {
        let existing: HashSet<String> = self
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        let fresh: Vec<Entry> = entries
            .into_iter()
            .filter(|entry| !existing.contains(&entry.name))
            .collect();
        if fresh.is_empty() {
            return;
        }
        self.entries.extend(fresh.iter().cloned());
        self.entries
            .sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.cmp(&b.name)));
        self.extra.push(spawn_batch(ctx, cache_dir, dir, fresh));
    }
}

/// 吸收一批后台结果。
fn absorb_batch(
    batch: &mut Batch,
    meta: &mut HashMap<String, Meta>,
    source: &mut HashMap<String, Identity>,
    icons: &mut HashMap<String, Option<egui::TextureHandle>>,
    ctx: &egui::Context,
) {
    if !batch.meta_done {
        loop {
            match batch.meta_rx.try_recv() {
                Ok((name, value)) => {
                    if let Some(value) = value {
                        meta.insert(name, value);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    batch.meta_done = true;
                    break;
                }
            }
        }
    }
    if !batch.source_done {
        loop {
            match batch.source_rx.try_recv() {
                Ok((name, identity)) => {
                    source.insert(name, identity);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    batch.source_done = true;
                    break;
                }
            }
        }
    }
    if !batch.icon_done {
        let mut budget = ICON_BUDGET;
        loop {
            if budget == 0 {
                break;
            }
            match batch.icon_rx.try_recv() {
                Ok((name, icon)) => {
                    let color = egui::ColorImage::from_rgba_unmultiplied(
                        [icon.width, icon.height],
                        &icon.rgba,
                    );
                    let texture = ctx.load_texture(
                        format!("mod-icon-{name}"),
                        color,
                        egui::TextureOptions::LINEAR,
                    );
                    icons.insert(name, Some(texture));
                    budget -= 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    batch.icon_done = true;
                    break;
                }
            }
        }
    }
}

/// 读一个目录，按「目录在前、名字排序」返回条目。
pub fn read_entries(dir: &Path, kind: super::pages::instance::ContentKind) -> Vec<Entry> {
    let mut entries: Vec<Entry> = std::fs::read_dir(dir)
        .map(|read| {
            read.flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    let is_dir = path.is_dir();
                    if !is_dir {
                        let name = entry.file_name().to_string_lossy().to_lowercase();
                        let exts = kind.exts();
                        if !exts.is_empty() && !exts.iter().any(|ext| name.ends_with(ext)) {
                            return None;
                        }
                    }
                    Some(Entry {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        key: String::new(),
                        is_dir,
                        enabled: true,
                        size: entry.metadata().map(|meta| meta.len()).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // 文件名就是稳定键；启用状态由 `.disabled` 后缀推出。
    // 注意：启停会改名，但批量操作成功后选择集合会清空，所以按文件名认不会丢选中。
    for entry in &mut entries {
        entry.key = entry.name.clone();
        entry.enabled = entry.is_dir || !entry.name.ends_with(crate::core::mods::DISABLED_SUFFIX);
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.cmp(&b.name)));
    entries
}

/// 给模组目录起一个后台扫描，结果通过 [`Scan`] 逐条推进来。
pub fn start(ctx: egui::Context, cache_dir: PathBuf, dir: PathBuf, entries: Vec<Entry>) -> Scan {
    let batch = spawn_batch(ctx, cache_dir, dir, entries.clone());
    Scan {
        entries,
        meta: HashMap::new(),
        source: HashMap::new(),
        icons: HashMap::new(),
        batch,
        extra: Vec::new(),
    }
}

/// 给一批文件起后台扫描线程，返回接收端。
fn spawn_batch(ctx: egui::Context, cache_dir: PathBuf, dir: PathBuf, entries: Vec<Entry>) -> Batch {
    let (meta_tx, meta_rx) = std::sync::mpsc::channel();
    let (source_tx, source_rx) = std::sync::mpsc::channel();
    let (icon_tx, icon_rx) = std::sync::mpsc::channel();
    let files: Vec<PathBuf> = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| dir.join(&entry.name))
        .collect();
    std::thread::spawn(move || run(ctx, cache_dir, files, meta_tx, source_tx, icon_tx));
    Batch {
        meta_rx,
        source_rx,
        icon_rx,
        meta_done: false,
        source_done: false,
        icon_done: false,
    }
}

type MetaTx = std::sync::mpsc::Sender<(String, Option<Meta>)>;
type SourceTx = std::sync::mpsc::Sender<(String, Identity)>;
type IconTx = std::sync::mpsc::Sender<(String, IconImage)>;

fn run(
    ctx: egui::Context,
    cache_dir: PathBuf,
    files: Vec<PathBuf>,
    meta_tx: MetaTx,
    source_tx: SourceTx,
    icon_tx: IconTx,
) {
    let started = std::time::Instant::now();
    let (pairs, shown) = scan_jars(&ctx, &cache_dir, &files, &meta_tx, &icon_tx);
    drop(meta_tx);
    tracing::debug!(ms = started.elapsed().as_millis(), "mod scan done");

    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let Ok(client) = identify::client() else {
        return;
    };
    // 图标不等识别整批做完：认出一个就开始取一个，屏幕上看得见的先出图。
    let (icon_req_tx, icon_req_rx) = tokio::sync::mpsc::unbounded_channel::<IconRequest>();
    let icons = runtime.spawn(load_icons_stream(
        ctx.clone(),
        client.clone(),
        cache_dir.clone(),
        icon_req_rx,
        icon_tx.clone(),
    ));
    let paths: HashMap<String, PathBuf> = pairs
        .iter()
        .map(|(name, path, _)| (name.clone(), path.clone()))
        .collect();
    // 先认列表最前面的一小批（屏幕上一眼看得见的），剩下的分块接着来。
    let mut found_names: HashSet<String> = HashSet::new();
    let mut first = true;
    {
        let mut sink = |name: &str, identity: &Identity| {
            if first {
                first = false;
                tracing::info!(
                    ms = started.elapsed().as_millis(),
                    "first mod identity shown"
                );
            }
            found_names.insert(name.to_owned());
            if !shown.contains(name)
                && let Some(path) = paths.get(name)
            {
                let _ = icon_req_tx.send(IconRequest {
                    name: name.to_owned(),
                    key: identity.project_id.clone(),
                    url: identity.icon_url.clone(),
                    path: path.clone(),
                    lookup: identity.source == "modrinth",
                });
            }
            let _ = source_tx.send((name.to_owned(), identity.clone()));
        };
        if runtime
            .block_on(identify::identify_many(
                &client, &cache_dir, &pairs, &mut sink,
            ))
            .is_err()
        {
            tracing::warn!("mod identity pass failed");
        }
    }
    let count = found_names.len();
    // 没认出来的退到 jar 自带的图，也走同一条队列。
    for (name, path, _) in &pairs {
        if shown.contains(name) || found_names.contains(name) {
            continue;
        }
        let _ = icon_req_tx.send(IconRequest {
            name: name.clone(),
            key: icon_key(path, name),
            url: None,
            path: path.clone(),
            lookup: false,
        });
    }
    drop(icon_req_tx);
    runtime.block_on(icons).ok();
    tracing::info!(
        count,
        ms = started.elapsed().as_millis(),
        "mod identity resolved"
    );
    tracing::debug!(ms = started.elapsed().as_millis(), "mod icons ready");
}

/// 并行读 jar：元数据、中文名、自带图标。返回（文件信息，已经用上图标的名字）。
fn scan_jars(
    ctx: &egui::Context,
    cache_dir: &Path,
    files: &[PathBuf],
    meta_tx: &MetaTx,
    icon_tx: &IconTx,
) -> (Vec<(String, PathBuf, String)>, HashSet<String>) {
    let meta_path = cache_dir.join("mods").join("meta.json");
    let cache: HashMap<String, CachedMeta> = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();

    let workers = files.len().clamp(1, 4);
    let chunk = files.len().div_ceil(workers).max(1);
    let mut handles = Vec::new();
    for slice in files.chunks(chunk) {
        let slice = slice.to_vec();
        let meta_tx = meta_tx.clone();
        let icon_tx = icon_tx.clone();
        let cache_dir = cache_dir.to_path_buf();
        let snapshot = cache.clone();
        let ctx = ctx.clone();
        handles.push(std::thread::spawn(move || {
            scan_slice(&ctx, &cache_dir, slice, &snapshot, &meta_tx, &icon_tx)
        }));
    }

    let mut pairs = Vec::new();
    let mut shown = HashSet::new();
    let mut merged = cache;
    for handle in handles {
        if let Ok((mut part, learned, done)) = handle.join() {
            for (key, entry) in learned {
                merged.insert(key, entry);
            }
            shown.extend(done);
            pairs.append(&mut part);
        }
    }
    if let Ok(text) = serde_json::to_string(&merged) {
        let _ = crate::core::config::atomic_write(&meta_path, text.as_bytes());
    }
    (pairs, shown)
}

fn scan_slice(
    ctx: &egui::Context,
    cache_dir: &Path,
    slice: Vec<PathBuf>,
    snapshot: &HashMap<String, CachedMeta>,
    meta_tx: &MetaTx,
    icon_tx: &IconTx,
) -> SliceResult {
    let mut pairs = Vec::new();
    let mut learned = Vec::new();
    let mut shown = HashSet::new();
    for path in slice {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let key = jar_key(&path);
        // 元数据解析规则变了就换一代，旧缓存不再复用（只影响 meta，不影响图标缓存）。
        let meta_key = key.as_ref().map(|key| format!("v2|{key}"));
        let icon_key = icon_key(&path, &name);
        let mut icon = identify::load_icon(cache_dir, &icon_key);
        let want_icon = icon.is_none();
        let cached = meta_key.as_ref().and_then(|key| snapshot.get(key)).cloned();
        let entry = match cached {
            Some(entry) => {
                // 元数据有缓存、图标却丢了（比如清了图标目录）：只补图标。
                if want_icon {
                    icon = mods::inspect(&path, true)
                        .icon
                        .as_deref()
                        .and_then(IconImage::decode);
                }
                entry
            }
            None => {
                let info = mods::inspect(&path, want_icon);
                if want_icon {
                    icon = info.icon.as_deref().and_then(IconImage::decode);
                }
                let entry = (
                    info.id.clone(),
                    info.name.clone(),
                    info.version.clone(),
                    info.chinese.clone(),
                );
                if let Some(key) = &meta_key {
                    learned.push((key.clone(), entry.clone()));
                }
                entry
            }
        };
        if let Some(icon) = &icon {
            identify::save_icon(cache_dir, &icon_key, icon);
        }
        let (id, stored_name, version, zh) = entry;
        let meta = if id.is_empty() && stored_name.is_empty() {
            None
        } else {
            // 主名称优先中文；有中文时把英文原名单独带上，搜索两边的叫法都能命中。
            let (name, english) = match zh {
                Some(zh) if !zh.is_empty() && zh != stored_name => (zh, Some(stored_name.clone())),
                _ => (stored_name.clone(), None),
            };
            Some((id.clone(), name, version, english))
        };
        if meta_tx.send((name.clone(), meta)).is_err() {
            return (pairs, learned, shown);
        }
        ctx.request_repaint();
        if let Some(icon) = icon {
            if icon_tx.send((name.clone(), icon)).is_err() {
                return (pairs, learned, shown);
            }
            shown.insert(name.clone());
            ctx.request_repaint();
        }
        pairs.push((name, path, id));
    }
    (pairs, learned, shown)
}

struct IconRequest {
    name: String,
    key: String,
    url: Option<String>,
    path: PathBuf,
    lookup: bool,
}

fn spawn_icon(
    set: &mut tokio::task::JoinSet<(String, Option<IconImage>)>,
    client: &reqwest::Client,
    cache_dir: &Path,
    item: IconRequest,
) {
    let client = client.clone();
    let cache_dir = cache_dir.to_path_buf();
    set.spawn(async move { load_mod_icon(&client, &cache_dir, item).await });
}

/// 图标并发取（磁盘缓存优先，缺失才联网），识别出一个就取一个，谁先好谁先发。
async fn load_icons_stream(
    ctx: egui::Context,
    client: reqwest::Client,
    cache_dir: PathBuf,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<IconRequest>,
    icon_tx: IconTx,
) {
    const CONCURRENCY: usize = 8;
    let mut inflight: tokio::task::JoinSet<(String, Option<IconImage>)> =
        tokio::task::JoinSet::new();
    let mut closed = false;
    loop {
        while inflight.len() < CONCURRENCY && !closed {
            match rx.try_recv() {
                Ok(item) => spawn_icon(&mut inflight, &client, &cache_dir, item),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => closed = true,
            }
        }
        if inflight.is_empty() {
            if closed {
                return;
            }
            match rx.recv().await {
                Some(item) => {
                    spawn_icon(&mut inflight, &client, &cache_dir, item);
                    continue;
                }
                None => return,
            }
        }
        let joined = if closed {
            inflight.join_next().await
        } else {
            tokio::select! {
                joined = inflight.join_next() => joined,
                item = rx.recv() => {
                    match item {
                        Some(item) => {
                            spawn_icon(&mut inflight, &client, &cache_dir, item);
                            continue;
                        }
                        None => {
                            closed = true;
                            continue;
                        }
                    }
                }
            }
        };
        if let Some(Ok((name, Some(icon)))) = joined
            && icon_tx.send((name, icon)).is_ok()
        {
            ctx.request_repaint();
        }
    }
}

/// 单张图标的取法：磁盘缓存 → 上游图标 → jar 自带图，全程带超时。
async fn load_mod_icon(
    client: &reqwest::Client,
    cache_dir: &Path,
    item: IconRequest,
) -> (String, Option<IconImage>) {
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
    let IconRequest {
        name,
        key,
        url,
        path,
        lookup,
    } = item;
    if let Some(icon) = identify::load_icon(cache_dir, &key) {
        return (name, Some(icon));
    }
    let url = match (url, lookup) {
        (Some(url), _) => Some(url),
        (None, true) => tokio::time::timeout(TIMEOUT, identify::project_icon_url(client, &key))
            .await
            .ok()
            .flatten(),
        (None, false) => None,
    };
    let (bytes, from_remote) = match url {
        Some(url) => {
            let remote = tokio::time::timeout(TIMEOUT, identify::fetch_icon(client, &url))
                .await
                .ok()
                .and_then(|result| result.ok());
            match remote {
                Some(bytes) => (Some(bytes), true),
                None => (mods::icon_bytes(&path, ""), false),
            }
        }
        None => (mods::icon_bytes(&path, ""), false),
    };
    let icon = bytes.as_deref().and_then(IconImage::decode);
    // 只有上游图标进缓存：jar 兜底图不能占住项目 id 这个键，
    // 否则上游图标地址修好之后也会一直显示旧图。
    if from_remote && let Some(icon) = &icon {
        identify::save_icon(cache_dir, &key, icon);
    }
    (name, icon)
}

/// 元数据缓存的键：文件名 + 大小 + 修改时间。
fn jar_key(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let secs = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!(
        "{}|{}|{secs}",
        path.file_name()?.to_string_lossy(),
        meta.len()
    ))
}

/// 图标缓存的键：跟着 jar 的文件名、大小和修改时间走，同名换版本不会继续显示旧图。
fn icon_key(path: &Path, name: &str) -> String {
    match jar_key(path) {
        Some(key) => format!("ico-{key}"),
        None => format!("jar-{name}"),
    }
}

/// 图标占位块的尺寸（卡片左边那一格）。
pub const ICON_SIZE: f32 = 32.0;

/// 画一格图标；没有图标时画一个浅色占位块，保证文字左边缘对齐。
pub fn draw_icon(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    icon: Option<&egui::TextureHandle>,
) -> egui::Rect {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ICON_SIZE, ICON_SIZE), egui::Sense::hover());
    match icon {
        Some(texture) => {
            let image = egui::Image::new(texture).fit_to_exact_size(rect.size());
            image.paint_at(ui, rect);
        }
        None => {
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(6), palette.panel);
        }
    }
    rect
}
