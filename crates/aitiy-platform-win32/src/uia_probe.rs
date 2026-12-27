use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{BOOL, Interface};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VT_I4};
use windows::Win32::UI::Accessibility::{
    AccessibleObjectFromWindow, AutomationElementMode_Full, CUIAutomation, IAccessible,
    IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement, TreeScope,
    TreeScope_Children, TreeScope_Element, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_GroupControlTypeId, UIA_IsOffscreenPropertyId,
    UIA_PaneControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetWindowRect, IsIconic, IsWindow,
    IsWindowVisible, PostMessageW, SendMessageTimeoutW, OBJID_CLIENT, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, WM_APP, WM_NULL,
};
use zui_core::{Point, Rect};

use crate::window_mgr::{deepest_child_hwnd_at, DetectedWindow, WindowHitChain};

pub const WM_AITIY_UIA_UPDATED: u32 = WM_APP + 215;

const COR_E_TIMEOUT: i32 = 0x8013_1505u32 as i32;
const CHILDID_SELF: i32 = 0;

#[derive(Debug, Clone)]
pub struct ProbeSnapshot {
    pub query_pt: Point,
    pub chain: WindowHitChain,
}

/// SnowAir-Lite style asynchronous, zero-freeze Window & Sub-Element Detector:
///
/// 1. **Point-Guided Lazy UIA Tree Descent** (using `IUIAutomation2` `ConnectionTimeout` +
///    `TransactionTimeout` and a `TreeScope_Element | TreeScope_Children` `CacheRequest` with
///    `ControlViewCondition` + `BoundingRectangle` / `IsOffscreen` / `ControlType`):
///    - Maintains a 3-window LRU cache of lazily expanded UIA nodes (up to 12,000 nodes / 80 levels
///      deep) so deep Chrome DOM, VS Code panels, WeChat items, and Explorer controls are reached
///      with 1 IPC call per expanded level and 0 IPC on subsequent cursor hits.
///    - Reverse Z-order child matching + transparent `Pane`/`Group` sibling backtracking (prevents
///      Electron/Chrome full-size overlay panes from swallowing hits!).
///    - Progressive live push every 32ms during deep descents + instant generation-token
///      cancellation when the cursor moves.
/// 2. **Dual-HWND Probe**: probes BOTH the top-level window AND the deepest visible child HWND
///    under the cursor, keeping whichever produces a tighter (smaller-area) innermost element.
/// 3. **MSAA (`IAccessible`) Automatic Fallback**: if UIA only returns the outer window frame,
///    calls `AccessibleObjectFromWindow(OBJID_CLIENT)` + `accHitTest` + `accLocation` (handling
///    `VT_DISPATCH`, `CHILDID_SELF`, and `VT_I4` child IDs with `get_accChild` fallback).
/// 4. **Desktop Icon Detection**: when hovering the desktop (`Progman` / `WorkerW` ->
///    `SysListView32`), detects individual desktop icons via UIA children, with monitor fallback.
/// 5. **Strictly-Contained Ancestor Chain**: returns clean strictly-enclosing rects from innermost
///    element -> parent panels -> full window so Wheel / Tab stepping is crisp and jitter-free.
pub struct AsyncUiaScanner {
    req_tx: mpsc::Sender<(u64, Point)>,
    latest_gen: Arc<AtomicU64>,
    latest_result: Arc<Mutex<Option<ProbeSnapshot>>>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<AtomicIsize>,
}

impl AsyncUiaScanner {
    pub fn spawn(windows: Vec<DetectedWindow>, notify_hwnd: Arc<AtomicIsize>) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<(u64, Point)>();
        let latest_gen = Arc::new(AtomicU64::new(0));
        let latest_result: Arc<Mutex<Option<ProbeSnapshot>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));

        let bg_gen = Arc::clone(&latest_gen);
        let bg_result = Arc::clone(&latest_result);
        let bg_stop = Arc::clone(&stop);
        let bg_hwnd = Arc::clone(&notify_hwnd);

        thread::spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let com_inited = hr.is_ok();

            let mut engine = SnowAirProbeEngine::new(windows);

            while !bg_stop.load(Ordering::Relaxed) {
                let first = match req_rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(item) => item,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                // Always jump straight to the latest cursor position
                let mut latest = first;
                while let Ok(newer) = req_rx.try_recv() {
                    latest = newer;
                }
                let (my_gen, phys_pt) = latest;
                if bg_stop.load(Ordering::Relaxed) || bg_gen.load(Ordering::Acquire) != my_gen {
                    continue;
                }

                let push_snapshot = |chain: WindowHitChain| {
                    if let Ok(mut slot) = bg_result.lock() {
                        *slot = Some(ProbeSnapshot {
                            query_pt: phys_pt,
                            chain,
                        });
                    }
                    notify_overlay(&bg_hwnd);
                };

                if let Some(chain) =
                    engine.probe_at_point(phys_pt, my_gen, &bg_gen, &bg_stop, &push_snapshot)
                {
                    push_snapshot(chain);
                }
            }

            // Explicitly release all COM objects BEFORE CoUninitialize!
            drop(engine);
            if com_inited {
                unsafe {
                    CoUninitialize();
                }
            }
        });

        Self {
            req_tx,
            latest_gen,
            latest_result,
            stop,
            notify_hwnd,
        }
    }

    /// Submits a new physical cursor position for asynchronous point-guided probing.
    /// Automatically cancels any superseded in-flight probe via generation token.
    pub fn update_cursor(&self, phys_pt: Point) {
        let seq = self.latest_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.req_tx.send((seq, phys_pt));
    }

    /// Non-blocking read of the latest completed (or progressive) probe chain if its
    /// innermost region still contains `phys_pt`.
    pub fn latest_chain_for(&self, phys_pt: Point) -> Option<WindowHitChain> {
        let guard = self.latest_result.try_lock().ok()?;
        let snap = guard.as_ref()?;
        let dist = ((snap.query_pt.x - phys_pt.x).powi(2) + (snap.query_pt.y - phys_pt.y).powi(2))
            .sqrt();
        // Reuse cached result if cursor is still inside the probed innermost element OR within 1px
        let hit_inner = snap
            .chain
            .levels_phys
            .first()
            .is_some_and(|r| r.contains(phys_pt));
        if hit_inner || dist <= 2.0 {
            Some(snap.chain.clone())
        } else {
            None
        }
    }

    pub fn stop(&self) {
        self.notify_hwnd.store(0, Ordering::Release);
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for AsyncUiaScanner {
    fn drop(&mut self) {
        self.stop();
    }
}

struct UiaContext {
    uia: IUIAutomation,
    uia2: Option<IUIAutomation2>,
    cache_req: IUIAutomationCacheRequest,
}

impl UiaContext {
    fn create() -> Option<Self> {
        unsafe {
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let uia2: Option<IUIAutomation2> = uia.cast().ok();
            let cache_req = uia.CreateCacheRequest().ok()?;
            cache_req.AddProperty(UIA_BoundingRectanglePropertyId).ok()?;
            let _ = cache_req.AddProperty(UIA_IsOffscreenPropertyId);
            let _ = cache_req.AddProperty(UIA_ControlTypePropertyId);
            // TreeScope_Element (1) | TreeScope_Children (2) = 3:
            // Fetches the node AND all its direct children with cached properties in 1 IPC call!
            let _ = cache_req.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0));
            let _ = cache_req.SetAutomationElementMode(AutomationElementMode_Full);
            if let Ok(cond) = uia.ControlViewCondition() {
                let _ = cache_req.SetTreeFilter(&cond);
            }
            Some(Self {
                uia,
                uia2,
                cache_req,
            })
        }
    }

    fn set_timeout(&self, ms: u32) {
        if let Some(ref uia2) = self.uia2 {
            let clamped = ms.clamp(1, 60_000);
            unsafe {
                let _ = uia2.SetConnectionTimeout(clamped);
                let _ = uia2.SetTransactionTimeout(clamped);
            }
        }
    }
}

struct UiaNode {
    elem: Option<IUIAutomationElement>,
    rect: Rect,
    parent: Option<usize>,
    children: Vec<usize>,
    expanded: bool,
    failed: bool,
    is_pane_or_group: bool,
    retried_timeout: bool,
}

struct CachedUiaTree {
    hwnd: isize,
    win_rect: Rect,
    last_used: Instant,
    nodes: Vec<UiaNode>,
}

struct DesktopIconsCache {
    listview_hwnd: isize,
    rects: Vec<Rect>,
    fetched_at: Instant,
}

struct SnowAirProbeEngine {
    windows: Vec<DetectedWindow>,
    uia: Option<UiaContext>,
    /// 3-slot LRU cache of lazily expanded UIA trees (matching SnowAir-Lite `cmp r8, 3`).
    trees: Vec<CachedUiaTree>,
    desktop_icons: Option<DesktopIconsCache>,
}

impl SnowAirProbeEngine {
    fn new(windows: Vec<DetectedWindow>) -> Self {
        Self {
            windows,
            uia: UiaContext::create(),
            trees: Vec::with_capacity(3),
            desktop_icons: None,
        }
    }

    fn probe_at_point<F>(
        &mut self,
        phys_pt: Point,
        my_gen: u64,
        latest_gen: &AtomicU64,
        stop: &AtomicBool,
        on_progress: &F,
    ) -> Option<WindowHitChain>
    where
        F: Fn(WindowHitChain),
    {
        // 1. Find topmost visible top-level window in our Z-order snapshot
        let top_win = self
            .windows
            .iter()
            .find(|w| w.rect_phys.contains(phys_pt))
            .cloned();

        let Some(top_win) = top_win else {
            // Cursor is over the Windows desktop (no normal top-level window):
            // Probe Desktop icons (`Progman`/`WorkerW` -> `SysListView32`), fallback to monitor rect.
            return self.probe_desktop_at(phys_pt);
        };

        let (child_hwnd, child_rect) = deepest_child_hwnd_at(&top_win, phys_pt);
        let top_hwnd = top_win.hwnd;
        let top_rect = top_win.rect_phys;

        // 2. Point-guided lazy UIA descent on top-level window (up to 80 levels deep!)
        let mut best_chain: Vec<Rect> = Vec::new();
        let mut best_base_rect = top_rect;
        if self.uia.is_some() {
            let mut last_push = Instant::now();
            let title_clone = top_win.title.clone();
            let mut progress_cb = |partial_leaf_to_root: &[Rect]| {
                if last_push.elapsed() >= Duration::from_millis(32) {
                    last_push = Instant::now();
                    let cleaned = build_strict_chain(partial_leaf_to_root, top_rect);
                    if !cleaned.is_empty() {
                        on_progress(WindowHitChain {
                            hwnd: top_hwnd,
                            parent_rect_phys: top_rect,
                            title: title_clone.clone(),
                            levels_phys: cleaned,
                        });
                    }
                }
            };
            if let Some(chain) = self.descend_uia_for_hwnd(
                top_hwnd,
                top_rect,
                phys_pt,
                Duration::from_millis(220),
                my_gen,
                latest_gen,
                stop,
                &mut progress_cb,
            ) {
                if !chain.is_empty() {
                    best_chain = chain;
                }
            }

            // 3. Dual-HWND probe: if a distinct visible child HWND lies under the cursor
            //    (e.g. Chrome_RenderWidgetHostHWND / WebView2 / Win32 control), probe it too
            //    and adopt it if it yields a smaller (more precise) innermost element!
            let aborted = stop.load(Ordering::Relaxed) || latest_gen.load(Ordering::Acquire) != my_gen;
            if !aborted && child_hwnd != top_hwnd {
                let mut noop = |_: &[Rect]| {};
                if let Some(child_chain) = self.descend_uia_for_hwnd(
                    child_hwnd,
                    child_rect,
                    phys_pt,
                    Duration::from_millis(160),
                    my_gen,
                    latest_gen,
                    stop,
                    &mut noop,
                ) {
                    if let Some(child_inner) = child_chain.first() {
                        let adopt = match best_chain.first() {
                            None => true,
                            Some(top_inner) => {
                                (child_inner.width * child_inner.height)
                                    < (top_inner.width * top_inner.height)
                            }
                        };
                        if adopt {
                            best_chain = child_chain;
                            best_base_rect = child_rect;
                        }
                    }
                }
            }
        }

        // 4. MSAA (IAccessible) fallback when UIA found no sub-element smaller than the window frame
        let has_smaller_than_window = best_chain
            .first()
            .is_some_and(|r| !rects_nearly_equal(*r, best_base_rect, 4.0));
        if !has_smaller_than_window {
            if let Some(msaa_rect) = probe_msaa_at_point(child_hwnd, phys_pt, top_rect) {
                if !rects_nearly_equal(msaa_rect, top_rect, 4.0) {
                    best_chain.insert(0, msaa_rect);
                }
            }
        }

        // Also include child_rect as an intermediate level if distinct from innermost & top_rect
        if child_hwnd != top_hwnd
            && child_rect.contains(phys_pt)
            && !rects_nearly_equal(child_rect, top_rect, 4.0)
        {
            best_chain.push(child_rect);
        }

        let levels_phys = build_strict_chain(&best_chain, top_rect);
        Some(WindowHitChain {
            hwnd: top_hwnd,
            parent_rect_phys: top_rect,
            title: top_win.title,
            levels_phys,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn descend_uia_for_hwnd<F>(
        &mut self,
        hwnd_raw: isize,
        win_rect: Rect,
        phys_pt: Point,
        budget: Duration,
        my_gen: u64,
        latest_gen: &AtomicU64,
        stop: &AtomicBool,
        on_progress: &mut F,
    ) -> Option<Vec<Rect>>
    where
        F: FnMut(&[Rect]),
    {
        let tree_idx = self.get_or_init_tree(hwnd_raw, win_rect)?;
        let deadline = Instant::now() + budget;
        let mut cur: usize = 0;

        for _depth in 0..80 {
            if stop.load(Ordering::Relaxed) || latest_gen.load(Ordering::Acquire) != my_gen {
                break;
            }
            if !self.expand_tree_node(tree_idx, cur, deadline, my_gen, latest_gen, stop) {
                break;
            }

            // Reverse order search (last child -> first child = front-most Z-order in UIA!)
            let next_child = {
                let tree = &self.trees[tree_idx];
                tree.nodes[cur]
                    .children
                    .iter()
                    .rev()
                    .copied()
                    .find(|&ci| tree.nodes[ci].rect.contains(phys_pt))
            };

            if let Some(next_idx) = next_child {
                cur = next_idx;
                let partial = collect_ancestor_chain(&self.trees[tree_idx], cur, phys_pt);
                if !partial.is_empty() {
                    on_progress(&partial);
                }
            } else {
                // Transparent Pane / Group sibling fallback (SnowAir sub_193c60):
                // If an empty full-size Pane/Group container sits over siblings with the exact same
                // rect as its parent, backtrack to parent and try earlier siblings!
                if let Some(sib) =
                    find_sibling_under_transparent_overlay(&self.trees[tree_idx], cur, phys_pt)
                {
                    cur = sib;
                } else {
                    break;
                }
            }
        }

        let chain = collect_ancestor_chain(&self.trees[tree_idx], cur, phys_pt);
        Some(chain)
    }

    fn get_or_init_tree(&mut self, hwnd_raw: isize, win_rect: Rect) -> Option<usize> {
        let now = Instant::now();
        if let Some(pos) = self.trees.iter().position(|t| {
            t.hwnd == hwnd_raw && rects_nearly_equal(t.win_rect, win_rect, 1.0)
        }) {
            self.trees[pos].last_used = now;
            return Some(pos);
        }

        let hwnd = HWND(hwnd_raw as *mut c_void);
        if !is_window_responsive(hwnd) {
            return None;
        }

        let uia = self.uia.as_ref()?;
        uia.set_timeout(600);
        let root_res = unsafe { uia.uia.ElementFromHandleBuildCache(hwnd, &uia.cache_req) };
        let root_elem = match root_res {
            Ok(el) => el,
            Err(e) if e.code().0 == COR_E_TIMEOUT => {
                uia.set_timeout(600);
                unsafe { uia.uia.ElementFromHandleBuildCache(hwnd, &uia.cache_req).ok()? }
            }
            Err(_) => return None,
        };

        // 3-slot LRU eviction (matching SnowAir-Lite)
        let slot = if self.trees.len() >= 3 {
            let oldest = self
                .trees
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| t.last_used)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.trees[oldest] = CachedUiaTree {
                hwnd: hwnd_raw,
                win_rect,
                last_used: now,
                nodes: vec![UiaNode {
                    elem: Some(root_elem),
                    rect: win_rect,
                    parent: None,
                    children: Vec::new(),
                    expanded: false,
                    failed: false,
                    is_pane_or_group: false,
                    retried_timeout: false,
                }],
            };
            oldest
        } else {
            self.trees.push(CachedUiaTree {
                hwnd: hwnd_raw,
                win_rect,
                last_used: now,
                nodes: vec![UiaNode {
                    elem: Some(root_elem),
                    rect: win_rect,
                    parent: None,
                    children: Vec::new(),
                    expanded: false,
                    failed: false,
                    is_pane_or_group: false,
                    retried_timeout: false,
                }],
            });
            self.trees.len() - 1
        };
        Some(slot)
    }

    fn expand_tree_node(
        &mut self,
        tree_idx: usize,
        node_idx: usize,
        deadline: Instant,
        my_gen: u64,
        latest_gen: &AtomicU64,
        stop: &AtomicBool,
    ) -> bool {
        let Some(uia) = self.uia.as_ref() else {
            return false;
        };
        let tree = &mut self.trees[tree_idx];
        if node_idx >= tree.nodes.len() {
            return false;
        }
        if tree.nodes[node_idx].expanded {
            return true;
        }
        if tree.nodes[node_idx].failed {
            return false;
        }
        let Some(elem) = tree.nodes[node_idx].elem.clone() else {
            tree.nodes[node_idx].failed = true;
            return false;
        };

        let now = Instant::now();
        if now >= deadline || stop.load(Ordering::Relaxed) || latest_gen.load(Ordering::Acquire) != my_gen {
            return false;
        }
        let rem_ms = deadline.saturating_duration_since(now).as_millis() as u32;
        if rem_ms <= 1 {
            return false;
        }
        uia.set_timeout(rem_ms.min(240));

        // Node 0 already carries cached children from ElementFromHandleBuildCache!
        let cached_holder: Option<IUIAutomationElement> = if node_idx == 0 {
            Some(elem)
        } else {
            match unsafe { elem.BuildUpdatedCache(&uia.cache_req) } {
                Ok(updated) => Some(updated),
                Err(e) if e.code().0 == COR_E_TIMEOUT && !tree.nodes[node_idx].retried_timeout => {
                    tree.nodes[node_idx].retried_timeout = true;
                    let rem2 = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
                    if rem2 > 1 {
                        uia.set_timeout(rem2.min(240));
                        unsafe { elem.BuildUpdatedCache(&uia.cache_req).ok() }
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        };

        let Some(holder) = cached_holder else {
            tree.nodes[node_idx].failed = true;
            return false;
        };

        let Ok(children) = (unsafe { holder.GetCachedChildren() }) else {
            tree.nodes[node_idx].failed = true;
            return false;
        };
        let len = unsafe { children.Length().unwrap_or(0) };
        let win_rect = tree.win_rect;
        let orig_nodes_len = tree.nodes.len();
        tree.nodes[node_idx].children.clear();

        for i in 0..len {
            if (i & 0x3F) == 0
                && (Instant::now() >= deadline
                    || stop.load(Ordering::Relaxed)
                    || latest_gen.load(Ordering::Acquire) != my_gen)
            {
                // Roll back partial children so retrying this node later never duplicates entries
                tree.nodes.truncate(orig_nodes_len);
                tree.nodes[node_idx].children.clear();
                return false;
            }
            if tree.nodes.len() >= 12_000 {
                break;
            }
            let Ok(child) = (unsafe { children.GetElement(i) }) else {
                continue;
            };
            if unsafe { child.CachedIsOffscreen().ok().is_some_and(|b| b.as_bool()) } {
                continue;
            }
            let Ok(rc) = (unsafe { child.CachedBoundingRectangle() }) else {
                continue;
            };
            let raw = Rect::new(
                rc.left as f32,
                rc.top as f32,
                (rc.right - rc.left) as f32,
                (rc.bottom - rc.top) as f32,
            );
            let Some(clipped) = clip_rect_min(raw, win_rect, 2.0) else {
                continue;
            };
            let ct = unsafe { child.CachedControlType().ok() };
            let is_pane_or_group = matches!(
                ct,
                Some(id) if id == UIA_PaneControlTypeId || id == UIA_GroupControlTypeId
            );
            let child_idx = tree.nodes.len();
            tree.nodes.push(UiaNode {
                elem: Some(child),
                rect: clipped,
                parent: Some(node_idx),
                children: Vec::new(),
                expanded: false,
                failed: false,
                is_pane_or_group,
                retried_timeout: false,
            });
            tree.nodes[node_idx].children.push(child_idx);
        }

        tree.nodes[node_idx].expanded = true;
        tree.last_used = Instant::now();
        true
    }

    fn probe_desktop_at(&mut self, phys_pt: Point) -> Option<WindowHitChain> {
        let mon_rect = monitor_rect_at(phys_pt);
        let mut levels = Vec::new();

        if let Some(listview_hwnd) = find_desktop_listview_hwnd(phys_pt) {
            let need_refresh = self.desktop_icons.as_ref().is_none_or(|c| {
                c.listview_hwnd != listview_hwnd || c.fetched_at.elapsed() > Duration::from_secs(5)
            });
            if need_refresh {
                let rects = self.scan_desktop_icons(listview_hwnd);
                self.desktop_icons = Some(DesktopIconsCache {
                    listview_hwnd,
                    rects,
                    fetched_at: Instant::now(),
                });
            }
            if let Some(ref cache) = self.desktop_icons {
                if let Some(icon_rect) = cache
                    .rects
                    .iter()
                    .copied()
                    .filter(|r| r.contains(phys_pt))
                    .min_by(|a, b| {
                        (a.width * a.height)
                            .partial_cmp(&(b.width * b.height))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                {
                    levels.push(icon_rect);
                }
            }
        }

        if let Some(mr) = mon_rect {
            if !levels.iter().any(|r| rects_nearly_equal(*r, mr, 4.0)) {
                levels.push(mr);
            }
            return Some(WindowHitChain {
                hwnd: 0,
                parent_rect_phys: mr,
                title: "桌面".into(),
                levels_phys: levels,
            });
        }
        None
    }

    fn scan_desktop_icons(&self, listview_hwnd: isize) -> Vec<Rect> {
        let Some(uia) = self.uia.as_ref() else {
            return Vec::new();
        };
        let hwnd = HWND(listview_hwnd as *mut c_void);
        if !is_window_responsive(hwnd) {
            return Vec::new();
        }
        uia.set_timeout(500);
        let Ok(root) = (unsafe { uia.uia.ElementFromHandleBuildCache(hwnd, &uia.cache_req) }) else {
            return Vec::new();
        };
        let Ok(children) = (unsafe { root.GetCachedChildren() }) else {
            return Vec::new();
        };
        let started = Instant::now();
        let len = unsafe { children.Length().unwrap_or(0) }.min(200);
        let mut out = Vec::with_capacity(len as usize);
        for i in 0..len {
            if started.elapsed() > Duration::from_millis(50) {
                break;
            }
            let Ok(child) = (unsafe { children.GetElement(i) }) else {
                continue;
            };
            if let Ok(rc) = unsafe { child.CachedBoundingRectangle() } {
                let w = (rc.right - rc.left) as f32;
                let h = (rc.bottom - rc.top) as f32;
                if w >= 4.0 && h >= 4.0 {
                    out.push(Rect::new(rc.left as f32, rc.top as f32, w, h));
                }
            }
        }
        out
    }
}

/// SnowAir `sub_193c60`: If descent stopped on a `Pane` or `Group` whose bounding rect equals its
/// parent's rect (an invisible wrapper layer), walk up and try earlier siblings containing `pt`.
fn find_sibling_under_transparent_overlay(
    tree: &CachedUiaTree,
    mut cur: usize,
    pt: Point,
) -> Option<usize> {
    while let Some(parent_idx) = tree.nodes[cur].parent {
        if !tree.nodes[cur].is_pane_or_group {
            return None;
        }
        if !rects_nearly_equal(tree.nodes[cur].rect, tree.nodes[parent_idx].rect, 1.0) {
            return None;
        }
        for &sib in &tree.nodes[parent_idx].children {
            if sib == cur {
                break;
            }
            if tree.nodes[sib].rect.contains(pt) {
                return Some(sib);
            }
        }
        cur = parent_idx;
    }
    None
}

/// Walks from `leaf` back to root, collecting rects containing `pt` (innermost first).
fn collect_ancestor_chain(tree: &CachedUiaTree, leaf: usize, pt: Point) -> Vec<Rect> {
    let mut out = Vec::new();
    let mut cur = Some(leaf);
    while let Some(idx) = cur {
        let node = &tree.nodes[idx];
        if node.rect.width >= 2.0 && node.rect.height >= 2.0 && node.rect.contains(pt) {
            out.push(node.rect);
        }
        cur = node.parent;
    }
    out
}

/// Builds a strictly-contained hierarchy from innermost element outward to `outer_rect`
/// (matching SnowAir `0x1954e5..0x195599`), eliminating duplicate/overlapping jitter levels.
fn build_strict_chain(raw_inner_to_outer: &[Rect], outer_rect: Rect) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::with_capacity(raw_inner_to_outer.len() + 1);
    for &r in raw_inner_to_outer {
        if r.width < 4.0 || r.height < 4.0 {
            continue;
        }
        match out.last().copied() {
            None => out.push(r),
            Some(prev) => {
                if !rects_nearly_equal(prev, r, 3.0) && rect_encloses(r, prev) {
                    out.push(r);
                }
            }
        }
    }
    if out.is_empty() {
        out.push(outer_rect);
    } else if let Some(last) = out.last().copied() {
        if !rects_nearly_equal(last, outer_rect, 3.0) && rect_encloses(outer_rect, last) {
            out.push(outer_rect);
        }
    }
    out
}

/// SnowAir `0x1940a4`: MSAA `IAccessible` fallback using `AccessibleObjectFromWindow(OBJID_CLIENT)`
/// -> `accHitTest(x, y)` -> `accLocation` (handles `VT_DISPATCH`, `CHILDID_SELF`, and `VT_I4` child IDs).
fn probe_msaa_at_point(hwnd_raw: isize, phys_pt: Point, clip_bounds: Rect) -> Option<Rect> {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return None;
    }
    if !is_window_responsive(hwnd) {
        return None;
    }

    let mut raw_ptr: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        AccessibleObjectFromWindow(hwnd, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut raw_ptr)
    };
    if hr.is_err() || raw_ptr.is_null() {
        return None;
    }
    let acc: IAccessible = unsafe { IAccessible::from_raw(raw_ptr) };

    let px = phys_pt.x.round() as i32;
    let py = phys_pt.y.round() as i32;
    let hit = unsafe { acc.accHitTest(px, py).ok()? };
    let vt = unsafe { hit.Anonymous.Anonymous.vt };

    let mut result_rect: Option<Rect> = None;
    if vt == VT_DISPATCH {
        if let Some(disp) = unsafe { hit.Anonymous.Anonymous.Anonymous.pdispVal.as_ref() } {
            if let Ok(child_acc) = disp.cast::<IAccessible>() {
                result_rect = query_acc_location(&child_acc, CHILDID_SELF, px, py);
            }
        }
    } else if vt == VT_I4 {
        let child_id = unsafe { hit.Anonymous.Anonymous.Anonymous.lVal };
        if child_id == CHILDID_SELF {
            result_rect = query_acc_location(&acc, CHILDID_SELF, px, py);
        } else {
            result_rect = query_acc_location(&acc, child_id, px, py).or_else(|| {
                let child_var = VARIANT::from(child_id);
                let disp: IDispatch = unsafe { acc.get_accChild(&child_var).ok()? };
                let child_acc: IAccessible = disp.cast().ok()?;
                query_acc_location(&child_acc, CHILDID_SELF, px, py)
            });
        }
    }

    result_rect.and_then(|r| clip_rect_min(r, clip_bounds, 4.0))
}

fn query_acc_location(acc: &IAccessible, child_id: i32, px: i32, py: i32) -> Option<Rect> {
    let mut left = 0i32;
    let mut top = 0i32;
    let mut width = 0i32;
    let mut height = 0i32;
    let var = VARIANT::from(child_id);
    unsafe {
        acc.accLocation(&mut left, &mut top, &mut width, &mut height, &var)
            .ok()?;
    }
    if width >= 4
        && height >= 4
        && px >= left
        && px < left + width
        && py >= top
        && py < top + height
    {
        Some(Rect::new(
            left as f32,
            top as f32,
            width as f32,
            height as f32,
        ))
    } else {
        None
    }
}

/// Finds the Windows desktop icon ListView (`Progman` / `WorkerW` -> child `SysListView32`)
/// containing `phys_pt` (matching SnowAir `0x1946a4..0x1948aa`).
fn find_desktop_listview_hwnd(phys_pt: Point) -> Option<isize> {
    struct DesktopCtx {
        x: i32,
        y: i32,
        found: isize,
    }

    unsafe extern "system" fn find_listview_child(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut DesktopCtx) };
        if unsafe { !IsWindowVisible(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut cls = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, &mut cls) };
        if len <= 0 {
            return BOOL(1);
        }
        let name = String::from_utf16_lossy(&cls[..len as usize]);
        if name != "SysListView32" {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc).is_ok() }
            && ctx.x >= rc.left
            && ctx.x < rc.right
            && ctx.y >= rc.top
            && ctx.y < rc.bottom
        {
            ctx.found = hwnd.0 as isize;
            return BOOL(0);
        }
        BOOL(1)
    }

    unsafe extern "system" fn find_desktop_host(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut DesktopCtx) };
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut cls = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, &mut cls) };
        if len <= 0 {
            return BOOL(1);
        }
        let name = String::from_utf16_lossy(&cls[..len as usize]);
        if name != "Progman" && name != "WorkerW" {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc).is_ok() }
            && ctx.x >= rc.left
            && ctx.x < rc.right
            && ctx.y >= rc.top
            && ctx.y < rc.bottom
        {
            unsafe {
                let _ = EnumChildWindows(
                    Some(hwnd),
                    Some(find_listview_child),
                    LPARAM(ctx as *mut DesktopCtx as isize),
                );
            }
            if ctx.found != 0 {
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut ctx = DesktopCtx {
        x: phys_pt.x.round() as i32,
        y: phys_pt.y.round() as i32,
        found: 0,
    };
    unsafe {
        let _ = EnumWindows(
            Some(find_desktop_host),
            LPARAM(&mut ctx as *mut DesktopCtx as isize),
        );
    }
    if ctx.found != 0 {
        Some(ctx.found)
    } else {
        None
    }
}

fn monitor_rect_at(phys_pt: Point) -> Option<Rect> {
    unsafe {
        let hmon = MonitorFromPoint(
            POINT {
                x: phys_pt.x.round() as i32,
                y: phys_pt.y.round() as i32,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        if hmon.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let rc = mi.rcMonitor;
            return Some(Rect::new(
                rc.left as f32,
                rc.top as f32,
                (rc.right - rc.left) as f32,
                (rc.bottom - rc.top) as f32,
            ));
        }
    }
    None
}

fn notify_overlay(notify_hwnd: &AtomicIsize) {
    let raw = notify_hwnd.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut c_void)),
                WM_AITIY_UIA_UPDATED,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn clip_rect_min(a: Rect, b: Rect, min_dim: f32) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    if x1 - x0 >= min_dim && y1 - y0 >= min_dim {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

fn rects_nearly_equal(a: Rect, b: Rect, tol: f32) -> bool {
    (a.x - b.x).abs() <= tol
        && (a.y - b.y).abs() <= tol
        && (a.width - b.width).abs() <= tol
        && (a.height - b.height).abs() <= tol
}

fn rect_encloses(outer: Rect, inner: Rect) -> bool {
    outer.x <= inner.x + 2.0
        && outer.y <= inner.y + 2.0
        && outer.right() >= inner.right() - 2.0
        && outer.bottom() >= inner.bottom() - 2.0
}

fn is_window_responsive(hwnd: HWND) -> bool {
    let mut res: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            30,
            Some(&mut res),
        )
    };
    ok.0 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_chain_filters_duplicates_and_enforces_containment() {
        let outer = Rect::new(0.0, 0.0, 1000.0, 700.0);
        let raw = vec![
            Rect::new(100.0, 100.0, 80.0, 32.0),  // button
            Rect::new(101.0, 100.0, 79.0, 32.0),  // near-dup wrapper -> dropped
            Rect::new(50.0, 80.0, 300.0, 400.0),  // sidebar panel -> kept
            Rect::new(400.0, 400.0, 200.0, 200.0), // non-enclosing -> dropped
        ];
        let chain = build_strict_chain(&raw, outer);
        assert_eq!(chain.len(), 3);
        assert_eq!(chain[0].width, 80.0);
        assert_eq!(chain[1].width, 300.0);
        assert_eq!(chain[2].width, 1000.0);
    }
}
