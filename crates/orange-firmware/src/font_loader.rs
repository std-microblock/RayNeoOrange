//! Static DTCM GPU glyph/mask buffers and boot-time offline CJK TrueType font loader.
//!
//! # Static DTCM Buffers (64-byte DMA aligned, `.bss` zero-initialized)
//! - [`GLYPH_ATLAS`]: `GlyphAtlas<512, 512, 512>` (~285 KiB `A8` LRU glyph atlas: `315` small + `30` large cells)
//! - [`MASK_TEXTURES`][]: [`GpuMaskTextures`] (~4.2 KiB pre-baked `L8` radial dimming & edge-fade ramps)
//! - [`NAND_STREAM_CACHE`]: 64-slot × 2 KiB LRU page cache (`128 KiB` `.bss`, zero stack usage)
//!
//! # Safe Offline Font Mount Order
//! 1. Verify SPI NAND is online (`nand_ok`, JEDEC `[C8, 81, C8]`), load Block 0 [`NandBbt`],
//!    and mount read-only LittleFS v2 [`LfsVolume`] over `nand_font` (`BbtPartition::Font`).
//! 2. Probe candidates in priority order:
//!    - Preferred CJK master names (`"SourceHanSansCN_Regular.ttf"`, `"sh_sans_cn_reg_sub.ttf"`),
//!    - Any other `.ttf` regular files discovered in `nand_font` root via `list_root`, sorted by
//!      descending size (largest CJK font first) for stock firmware version resilience,
//!    - Explicit `"RobotoCondensed-Light.ttf"` fallback last.
//! 3. Runtime-probe uncached AP PSRAM (`0x3A10_0000..`, up to `18 MiB` inside the `21 MiB`
//!    `0x3A10_0000..0x3B60_0000` AP window, low+high non-aliasing reversible test):
//!    - If probe passes AND file size `<= 18 MiB`, stream-read the TTF via [`LfsFileStreamer`]
//!      (single-pass zero-rewalk NAND page reads, feeding the SP805 watchdog and yielding
//!      cooperatively every 64 KiB so BLE stays responsive) and parse as `&'static [u8]`.
//!    - Otherwise stream directly through [`NandFontSource`] (backed by `LfsVolume`'s CTZ block
//!      cache + 64-slot 2 KiB LRU page cache).
//! 4. If `nand_font` is absent or unformatted (e.g. headless Renode without `--fonts`), stay
//!    gracefully on `None` (`GlyphAtlas` crisp ASCII fallback) without ever panicking.

use core::cell::{RefCell, UnsafeCell};
use core::mem::MaybeUninit;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::yield_now;
use orange_font::{FontData, GlyphAtlas, TtfFont};
use orange_gpu::{PathBuf, SourceDesc, to_gpu_bus_addr};
use orange_gpu_backend::{GpuMaskTextures, ICON_PATH_WORDS};
use orange_hal::log_println;
use orange_pac::mem;
use orange_storage::{
    LfsFile, LfsVolume, NandBbt, NandFlash, NandPartitionReader, ReadOnly,
};

/// Uncached AP PSRAM base address (`0x1A10_0000 + 0x2000_0000 = 0x3A10_0000`, MPU region 11).
const PSRAM_FONT_BASE: u32 = mem::PSRAM_AP_BASE + mem::PSRAM_UNCACHED_OFFSET;

/// Total AP PSRAM window length (`0x1B60_0000 - 0x1A10_0000 = 21 MiB`).
const PSRAM_AP_WINDOW_BYTES: usize = (mem::PSRAM_AP_END - mem::PSRAM_AP_BASE) as usize;

/// Maximum TTF file size copied into uncached AP PSRAM (`18 MiB`, `0x3A10_0000..0x3B30_0000`).
///
/// Leaves `3 MiB` free at the top of the `21 MiB` AP PSRAM window (well clear of `analog_boot`'s
/// `0x3B5F_FC00` probe tail; framebuffers, GPU workspace, and glyph atlas all live in DTCM).
const PSRAM_FONT_MAX_BYTES: usize = 18 * 1024 * 1024;

// Compile-time guard: ensure font PSRAM window stays strictly inside AP PSRAM with >= 2 MiB margin.
const _: () = {
    assert!(PSRAM_FONT_MAX_BYTES + 2 * 1024 * 1024 <= PSRAM_AP_WINDOW_BYTES);
};

/// Watchdog feed & Embassy cooperative yield cadence while streaming TTF into PSRAM (64 KiB = 32 NAND pages).
const PSRAM_YIELD_INTERVAL_BYTES: usize = 64 * 1024;

/// Single page-cache slot size for direct SPI NAND streaming fallback (matches 2 KiB NAND page).
const NAND_STREAM_CACHE_BYTES: usize = 2048;

/// Number of 2 KiB LRU page-cache slots for direct SPI NAND streaming fallback (`64 × 2 KiB = 128 KiB`).
/// Keeps `cmap`, `hmtx`, `loca`, and hot `glyf` pages simultaneously resident in DTCM during dense CJK rendering.
const NAND_STREAM_CACHE_SLOTS: usize = 64;

/// Maximum byte length of a dynamically discovered `.ttf` filename stored in static `.bss`.
const MAX_FONT_NAME_BYTES: usize = 64;

/// Maximum number of `.ttf` candidates collected when scanning `nand_font` root.
const MAX_DISCOVERED_FONTS: usize = 16;

/// Preferred CJK master filenames probed first before scanning `nand_font` root.
const PREFERRED_CJK_CANDIDATES: [&str; 2] = [
    "SourceHanSansCN_Regular.ttf",
    "sh_sans_cn_reg_sub.ttf",
];

/// Final explicit Latin fallback filename tried if no larger `.ttf` succeeded.
const FALLBACK_LATIN_CANDIDATE: &str = "RobotoCondensed-Light.ttf";

// ============================================================================
// Static 64-Byte Aligned DTCM Graphics Buffers (`.bss`, zero flash footprint)
// ============================================================================

#[repr(C, align(64))]
struct StaticGlyphAtlas(UnsafeCell<GlyphAtlas<512, 512, 512>>);
// SAFETY: Exclusive `&'static mut` ownership is handed out at most once via `GRAPHICS_TAKEN`.
unsafe impl Sync for StaticGlyphAtlas {}

#[repr(C, align(64))]
struct StaticMaskTextures(UnsafeCell<GpuMaskTextures>);
// SAFETY: Populated once during single-threaded display init before GC265 reads them.
unsafe impl Sync for StaticMaskTextures {}

struct StaticIconPath(UnsafeCell<PathBuf<ICON_PATH_WORDS>>);
// SAFETY: Exclusive `&'static mut` ownership is handed out at most once via `GRAPHICS_TAKEN`.
unsafe impl Sync for StaticIconPath {}

static GLYPH_ATLAS: StaticGlyphAtlas = StaticGlyphAtlas(UnsafeCell::new(GlyphAtlas::new()));
static MASK_TEXTURES: StaticMaskTextures = StaticMaskTextures(UnsafeCell::new(GpuMaskTextures::new()));
static ICON_PATH_SCRATCH: StaticIconPath = StaticIconPath(UnsafeCell::new(PathBuf::new()));
static GRAPHICS_TAKEN: AtomicBool = AtomicBool::new(false);

/// Owned handle to the static DTCM `A8` glyph atlas, pre-baked `L8` overlay textures, and
/// reusable `.bss` icon path scratch buffer (eliminating 2.5 KiB per-call stack frames).
pub struct GraphicsBuffers {
    pub atlas: &'static mut GlyphAtlas<512, 512, 512>,
    pub atlas_bus_addr: u32,
    pub radial_mask_src: SourceDesc,
    pub edge_fade_src: SourceDesc,
    pub icon_scratch: &'static mut PathBuf<ICON_PATH_WORDS>,
}

/// Acquire the static 64-byte-aligned DTCM [`GlyphAtlas`] and populate [`GpuMaskTextures`].
///
/// Succeeds once per boot; returns `None` if already acquired.
pub fn init_graphics_buffers() -> Option<GraphicsBuffers> {
    if GRAPHICS_TAKEN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }

    // SAFETY: Atomic CAS guarantees unique one-time initialization and exclusive `&'static mut`.
    let atlas = unsafe { &mut *GLYPH_ATLAS.0.get() };
    let masks = unsafe { &mut *MASK_TEXTURES.0.get() };
    let icon_scratch = unsafe { &mut *ICON_PATH_SCRATCH.0.get() };
    masks.populate();
    // DTCM is Normal Non-Cacheable; DSB ensures pre-baked mask texels are globally visible on SysBus.
    cortex_m::asm::dsb();

    let atlas_bus_addr = to_gpu_bus_addr(atlas.pixels().as_ptr() as u32);
    let radial_mask_src = masks
        .radial
        .source_desc(to_gpu_bus_addr(masks.radial.as_ptr() as u32));
    let edge_fade_src = masks
        .edge_fade
        .source_desc(to_gpu_bus_addr(masks.edge_fade.as_ptr() as u32));

    Some(GraphicsBuffers {
        atlas,
        atlas_bus_addr,
        radial_mask_src,
        edge_fade_src,
        icon_scratch,
    })
}

// ============================================================================
// Unified Streaming / PSRAM FontData Source
// ============================================================================

struct NandCacheSlot {
    valid_start: usize,
    valid_len: usize,
    last_use: u32,
    buf: [u8; NAND_STREAM_CACHE_BYTES],
}

impl NandCacheSlot {
    const EMPTY: Self = Self {
        valid_start: 0,
        valid_len: 0,
        last_use: 0,
        buf: [0u8; NAND_STREAM_CACHE_BYTES],
    };
}

struct NandStreamCache {
    tick: u32,
    slots: [NandCacheSlot; NAND_STREAM_CACHE_SLOTS],
}

impl NandStreamCache {
    const fn new() -> Self {
        Self {
            tick: 0,
            slots: [NandCacheSlot::EMPTY; NAND_STREAM_CACHE_SLOTS],
        }
    }

    fn clear(&mut self) {
        self.tick = 0;
        for slot in &mut self.slots {
            slot.valid_start = 0;
            slot.valid_len = 0;
            slot.last_use = 0;
        }
    }
}

struct StaticNandCache(UnsafeCell<RefCell<NandStreamCache>>);
// SAFETY: Used exclusively by the single-instance `NandFontSource` inside `display_ui_task`.
unsafe impl Sync for StaticNandCache {}

static NAND_STREAM_CACHE: StaticNandCache =
    StaticNandCache(UnsafeCell::new(RefCell::new(NandStreamCache::new())));

/// Streaming [`FontData`] adapter over an open SPI NAND LittleFS file with a 64-slot × 2 KiB
/// static `.bss` LRU page cache and `LfsVolume`'s internal CTZ block-index cache.
pub struct NandFontSource {
    vol: LfsVolume<NandPartitionReader<'static, ReadOnly>>,
    file: LfsFile,
    cache: &'static RefCell<NandStreamCache>,
}

impl NandFontSource {
    fn new(
        vol: LfsVolume<NandPartitionReader<'static, ReadOnly>>,
        file: LfsFile,
        cache: &'static RefCell<NandStreamCache>,
    ) -> Self {
        cache.borrow_mut().clear();
        Self { vol, file, cache }
    }

    fn into_volume(self) -> LfsVolume<NandPartitionReader<'static, ReadOnly>> {
        self.vol
    }
}

impl FontData for NandFontSource {
    #[inline]
    fn len(&self) -> usize {
        self.file.size() as usize
    }

    fn read_at(&self, offset: usize, out: &mut [u8]) -> usize {
        let total = self.file.size() as usize;
        if offset >= total || out.is_empty() {
            return 0;
        }
        let want = out.len().min(total - offset);
        let mut done = 0usize;

        while done < want {
            let cur = offset + done;
            let rem = want - done;

            // Fast path: serve from any hit inside the 64-slot × 2 KiB LRU page cache.
            let mut cache = self.cache.borrow_mut();
            let mut hit_idx: Option<usize> = None;
            for (i, slot) in cache.slots.iter().enumerate() {
                if slot.valid_len > 0
                    && cur >= slot.valid_start
                    && cur < slot.valid_start + slot.valid_len
                {
                    hit_idx = Some(i);
                    break;
                }
            }

            if let Some(idx) = hit_idx {
                let tick = cache.tick.wrapping_add(1);
                cache.tick = tick;
                let slot = &mut cache.slots[idx];
                slot.last_use = tick;
                let rel = cur - slot.valid_start;
                let take = (slot.valid_len - rel).min(rem);
                out[done..done + take].copy_from_slice(&slot.buf[rel..rel + take]);
                done += take;
                continue;
            }

            // Large unaligned read (>= 2 KiB): read directly into caller buffer without polluting LRU.
            if rem >= NAND_STREAM_CACHE_BYTES {
                drop(cache);
                orange_boot::watchdog_feed();
                match self
                    .vol
                    .read_at(&self.file, cur as u32, &mut out[done..done + rem])
                {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        done += n;
                        continue;
                    }
                }
            }

            // Pick an empty slot or the least-recently-used slot (wrap-safe age comparison).
            let now_tick = cache.tick;
            let mut victim_idx = 0usize;
            let mut oldest_age = 0u32;
            for (i, slot) in cache.slots.iter().enumerate() {
                if slot.valid_len == 0 {
                    victim_idx = i;
                    break;
                }
                let age = now_tick.wrapping_sub(slot.last_use);
                if age >= oldest_age {
                    oldest_age = age;
                    victim_idx = i;
                }
            }

            // Refill 2 KiB page-aligned cache window from SPI NAND LittleFS.
            orange_boot::watchdog_feed();
            let aligned = cur & !(NAND_STREAM_CACHE_BYTES - 1);
            let read_len = NAND_STREAM_CACHE_BYTES.min(total - aligned);
            let tick = cache.tick.wrapping_add(1);
            cache.tick = tick;
            let slot = &mut cache.slots[victim_idx];
            match self
                .vol
                .read_at(&self.file, aligned as u32, &mut slot.buf[..read_len])
            {
                Ok(n) if n > 0 => {
                    slot.valid_start = aligned;
                    slot.valid_len = n;
                    slot.last_use = tick;
                    if cur >= aligned && cur < aligned + n {
                        let rel = cur - aligned;
                        let take = (n - rel).min(rem);
                        out[done..done + take].copy_from_slice(&slot.buf[rel..rel + take]);
                        done += take;
                    } else {
                        break;
                    }
                }
                _ => {
                    slot.valid_len = 0;
                    break;
                }
            }
        }

        done
    }
}

/// Concrete firmware [`FontData`] source (single monomorphization for [`Gc265Backend`]).
#[allow(clippy::large_enum_variant)]
pub enum FirmwareFontData {
    /// Full TTF file cached in uncached AP PSRAM (`0x3A10_0000..`) for zero-latency access.
    Psram(&'static [u8]),
    /// Direct streaming over SPI NAND LittleFS when PSRAM is unavailable or font > 18 MiB.
    Nand(NandFontSource),
}

impl FontData for FirmwareFontData {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Psram(s) => s.len(),
            Self::Nand(src) => src.len(),
        }
    }

    #[inline]
    fn read_at(&self, offset: usize, out: &mut [u8]) -> usize {
        match self {
            Self::Psram(s) => s.read_at(offset, out),
            Self::Nand(src) => src.read_at(offset, out),
        }
    }
}

// Static `.bss` holders so neither `NandBbt` (~1.8 KiB) nor `NandFontSource` nor discovered
// filenames ever bloat the 32 KiB Cortex-M55 stack or duplicate inside Embassy task arenas.
static NAND_FLASH: NandFlash<ReadOnly> = NandFlash::new();

struct StaticBbt(UnsafeCell<MaybeUninit<NandBbt>>);
unsafe impl Sync for StaticBbt {}

struct StaticFontData(UnsafeCell<MaybeUninit<FirmwareFontData>>);
unsafe impl Sync for StaticFontData {}

struct StaticFontName(UnsafeCell<[u8; MAX_FONT_NAME_BYTES]>);
unsafe impl Sync for StaticFontName {}

static NAND_BBT_SLOT: StaticBbt = StaticBbt(UnsafeCell::new(MaybeUninit::uninit()));
static FONT_DATA_SLOT: StaticFontData = StaticFontData(UnsafeCell::new(MaybeUninit::uninit()));
static FONT_NAME_SLOT: StaticFontName = StaticFontName(UnsafeCell::new([0u8; MAX_FONT_NAME_BYTES]));
static FONT_MOUNT_RAN: AtomicBool = AtomicBool::new(false);

/// Successfully mounted offline TrueType font handle.
pub struct MountedFont {
    pub ttf: TtfFont,
    pub data: &'static FirmwareFontData,
    pub name: &'static str,
    pub size_bytes: u32,
    pub in_psram: bool,
}

/// Persist a discovered font filename in static `.bss` so [`MountedFont::name`] is `&'static str`.
///
/// # Safety
/// Must be called at most once inside the `FONT_MOUNT_RAN`-guarded single-run initializer.
unsafe fn leak_font_name(name: &str) -> &'static str {
    let bytes = name.as_bytes();
    let len = bytes.len().min(MAX_FONT_NAME_BYTES);
    let slot = unsafe { &mut *FONT_NAME_SLOT.0.get() };
    slot[..len].copy_from_slice(&bytes[..len]);
    core::str::from_utf8(&slot[..len]).unwrap_or("unknown.ttf")
}

/// Runtime-probe uncached AP PSRAM across `[PSRAM_FONT_BASE, PSRAM_FONT_BASE + size)` with
/// reversible non-aliasing test patterns at both the base and top of the requested span.
fn probe_uncached_psram_range(size: usize) -> bool {
    const PAT_LO0: u32 = 0xA55A_5AA5;
    const PAT_LO1: u32 = !PAT_LO0;
    const PAT_HI0: u32 = 0x3C69_C396;
    const PAT_HI1: u32 = !PAT_HI0;

    if !(16..=PSRAM_FONT_MAX_BYTES).contains(&size) {
        return false;
    }

    let hi_off = ((size - 8) & !3) as u32;
    let lo_addr = PSRAM_FONT_BASE;
    let hi_addr = PSRAM_FONT_BASE.wrapping_add(hi_off);

    unsafe {
        let p_lo0 = lo_addr as *mut u32;
        let p_lo1 = (lo_addr + 4) as *mut u32;
        let p_hi0 = hi_addr as *mut u32;
        let p_hi1 = (hi_addr + 4) as *mut u32;

        let orig_lo0 = read_volatile(p_lo0);
        let orig_lo1 = read_volatile(p_lo1);
        let orig_hi0 = read_volatile(p_hi0);
        let orig_hi1 = read_volatile(p_hi1);

        // Write distinct patterns to both ends simultaneously to catch address wrap/aliasing.
        write_volatile(p_lo0, PAT_LO0);
        write_volatile(p_lo1, PAT_LO1);
        write_volatile(p_hi0, PAT_HI0);
        write_volatile(p_hi1, PAT_HI1);
        cortex_m::asm::dsb();

        let got_lo0 = read_volatile(p_lo0);
        let got_lo1 = read_volatile(p_lo1);
        let got_hi0 = read_volatile(p_hi0);
        let got_hi1 = read_volatile(p_hi1);

        write_volatile(p_hi0, orig_hi0);
        write_volatile(p_hi1, orig_hi1);
        write_volatile(p_lo0, orig_lo0);
        write_volatile(p_lo1, orig_lo1);
        cortex_m::asm::dsb();

        got_lo0 == PAT_LO0 && got_lo1 == PAT_LO1 && got_hi0 == PAT_HI0 && got_hi1 == PAT_HI1
    }
}

/// Check if the 4-byte SFNT header indicates a TrueType (`glyf`) outline font.
#[inline]
fn is_truetype_sfnt(hdr: [u8; 4]) -> bool {
    let tag = u32::from_be_bytes(hdr);
    tag == 0x0001_0000 || tag == 0x7472_7565 // 0x00010000 or 'true'
}

/// Case-insensitive check for a `.ttf` filename suffix.
#[inline]
fn has_ttf_extension(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() < 5 {
        return false;
    }
    let tail = &b[b.len() - 4..];
    tail[0] == b'.'
        && (tail[1] == b't' || tail[1] == b'T')
        && (tail[2] == b't' || tail[2] == b'T')
        && (tail[3] == b'f' || tail[3] == b'F')
}

#[derive(Clone, Copy)]
struct FontCandidate {
    name: [u8; MAX_FONT_NAME_BYTES],
    len: u8,
    size: u32,
}

impl FontCandidate {
    const EMPTY: Self = Self {
        name: [0u8; MAX_FONT_NAME_BYTES],
        len: 0,
        size: 0,
    };

    fn from_name(name: &str, size: u32) -> Option<Self> {
        let bytes = name.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_FONT_NAME_BYTES {
            return None;
        }
        let mut buf = [0u8; MAX_FONT_NAME_BYTES];
        buf[..bytes.len()].copy_from_slice(bytes);
        Some(Self {
            name: buf,
            len: bytes.len() as u8,
            size,
        })
    }

    #[inline]
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.len as usize]).unwrap_or("")
    }
}

/// Collect candidate `.ttf` filenames in priority order:
/// 1. Known preferred CJK names (`SourceHanSansCN_Regular.ttf`, `sh_sans_cn_reg_sub.ttf`)
/// 2. Any other `.ttf` regular files in `nand_font` root sorted by descending file size
///    (so renamed CJK master fonts always beat small Latin-only subsets)
/// 3. Explicit `RobotoCondensed-Light.ttf` fallback if not already included.
fn collect_font_candidates(
    vol: &LfsVolume<NandPartitionReader<'static, ReadOnly>>,
) -> ([FontCandidate; MAX_DISCOVERED_FONTS + 3], usize, usize) {
    let mut list = [FontCandidate::EMPTY; MAX_DISCOVERED_FONTS + 3];
    let mut count = 0usize;

    // 1. Preferred CJK names first.
    for &name in &PREFERRED_CJK_CANDIDATES {
        if let Some(c) = FontCandidate::from_name(name, u32::MAX) {
            list[count] = c;
            count += 1;
        }
    }

    // 2. Discover any `.ttf` files present in `nand_font` root via directory listing.
    let mut discovered = [FontCandidate::EMPTY; MAX_DISCOVERED_FONTS];
    let mut disc_count = 0usize;
    let mut root_entries = 0usize;

    orange_boot::watchdog_feed();
    vol.list_root(|name, size| {
        root_entries += 1;
        if size < 12 || !has_ttf_extension(name) {
            return;
        }
        if PREFERRED_CJK_CANDIDATES.contains(&name) {
            return;
        }
        let Some(cand) = FontCandidate::from_name(name, size) else {
            return;
        };
        if disc_count < MAX_DISCOVERED_FONTS {
            discovered[disc_count] = cand;
            disc_count += 1;
        } else {
            // Keep the largest `MAX_DISCOVERED_FONTS` `.ttf` files if root has > 16 fonts.
            let mut min_i = 0usize;
            for i in 1..MAX_DISCOVERED_FONTS {
                if discovered[i].size < discovered[min_i].size {
                    min_i = i;
                }
            }
            if cand.size > discovered[min_i].size {
                discovered[min_i] = cand;
            }
        }
    });

    // Sort discovered `.ttf` entries by descending byte size (largest CJK font first).
    for i in 1..disc_count {
        let key = discovered[i];
        let mut j = i;
        while j > 0 && discovered[j - 1].size < key.size {
            discovered[j] = discovered[j - 1];
            j -= 1;
        }
        discovered[j] = key;
    }

    let mut has_fallback_latin = false;
    for item in &discovered[..disc_count] {
        if item.as_str() == FALLBACK_LATIN_CANDIDATE {
            has_fallback_latin = true;
        }
        if count < list.len() {
            list[count] = *item;
            count += 1;
        }
    }

    // 3. Explicit Latin fallback last if not already discovered in root listing.
    if !has_fallback_latin
        && count < list.len()
        && let Some(c) = FontCandidate::from_name(FALLBACK_LATIN_CANDIDATE, 0)
    {
        list[count] = c;
        count += 1;
    }

    (list, count, root_entries)
}

/// Stream a LittleFS font file into uncached AP PSRAM (`0x3A10_0000..`) in single-pass NAND page
/// order via [`orange_storage::LfsFileStreamer`], feeding the SP805 watchdog and yielding
/// cooperatively every 64 KiB (32 pages) so BLE diagnostics remain responsive and WDT never trips.
async fn load_file_to_psram(
    vol: &LfsVolume<NandPartitionReader<'static, ReadOnly>>,
    file: &LfsFile,
) -> Option<&'static [u8]> {
    let size = file.size() as usize;
    if !(12..=PSRAM_FONT_MAX_BYTES).contains(&size) {
        return None;
    }
    if !probe_uncached_psram_range(size) {
        return None;
    }

    // SAFETY: `probe_uncached_psram_range(size)` verified non-aliasing RW memory across
    // `PSRAM_FONT_BASE..PSRAM_FONT_BASE + size` inside AP's 21 MiB uncached PSRAM window
    // (MPU region 11), and `mount_offline_font` runs at most once per boot.
    let dst = unsafe { core::slice::from_raw_parts_mut(PSRAM_FONT_BASE as *mut u8, size) };
    orange_boot::watchdog_feed();
    let mut streamer = vol.stream_file(file, size).ok()?;

    while !streamer.is_done() {
        match streamer.read_next_chunk(vol, dst, PSRAM_YIELD_INTERVAL_BYTES) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {
                orange_boot::watchdog_feed();
                yield_now().await;
            }
        }
    }

    if streamer.bytes_read() != size {
        return None;
    }

    cortex_m::asm::dsb();
    orange_boot::watchdog_feed();
    // SAFETY: Slice is fully initialized and permanently retained in uncached AP PSRAM.
    Some(unsafe { core::slice::from_raw_parts(PSRAM_FONT_BASE as *const u8, size) })
}

/// Safely mount an offline TrueType CJK font from SPI NAND `nand_font` LittleFS.
///
/// Never panics: on unformatted NAND, missing files, or parse errors, logs
/// `[FONT] fallback ASCII` and returns `None` so `GlyphAtlas` uses its crisp ASCII fallback.
pub async fn mount_offline_font(nand_ok: bool) -> Option<MountedFont> {
    if FONT_MOUNT_RAN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }

    if !nand_ok {
        log_println!("[FONT] fallback ASCII (SPI NAND not ready)");
        return None;
    }

    orange_boot::watchdog_feed();
    let bbt = match NandBbt::load(&NAND_FLASH) {
        Ok(b) => b,
        Err(e) => {
            log_println!("[FONT] fallback ASCII (BBT load err: {:?})", e);
            return None;
        }
    };
    log_println!(
        "[FONT] BBT loaded | from_flash={} seq={} slot={}",
        bbt.from_flash,
        bbt.seq,
        bbt.slot
    );

    // SAFETY: Written once inside `FONT_MOUNT_RAN`-guarded single-run initializer.
    let bbt_ref: &'static NandBbt = unsafe {
        let slot = &mut *NAND_BBT_SLOT.0.get();
        slot.write(bbt);
        slot.assume_init_ref()
    };

    orange_boot::watchdog_feed();
    yield_now().await;
    let mut vol = match LfsVolume::mount(NandPartitionReader::font(&NAND_FLASH, bbt_ref)) {
        Ok(v) => v,
        Err(e) => {
            log_println!("[FONT] fallback ASCII (nand_font LittleFS mount: {:?})", e);
            return None;
        }
    };
    log_println!(
        "[FONT] nand_font LittleFS v{}.{} mounted ({} x {}KiB blocks)",
        vol.disk_version() >> 16,
        vol.disk_version() & 0xFFFF,
        vol.block_count(),
        vol.block_size() / 1024
    );
    yield_now().await;

    let (candidates, cand_count, root_entries) = collect_font_candidates(&vol);
    log_println!(
        "[FONT] root scan: {} entries, {} TTF candidates",
        root_entries,
        cand_count
    );
    yield_now().await;

    // Only probe/touch uncached AP PSRAM (`0x3A10_0000`) when `analog_boot()` verified that the
    // PSRAM PHY DLL is locked (`AnalogState::StockApplied`). On real BES1700 silicon where BOOT2
    // hands off with unlocked PSRAM PHY DLL (`0x5051 == 0x0020`, `S3=00000402`), touching PSRAM
    // risks an AHB bus stall; streaming directly via `NandFontSource` mounts in < 50 ms instead!
    let psram_phy_ready =
        orange_boot::last_analog_report().state == orange_boot::analog::AnalogState::StockApplied;
    let psram_base_ok = psram_phy_ready && probe_uncached_psram_range(64);
    if !psram_phy_ready {
        log_println!(
            "[FONT] PSRAM PHY not locked (analog={}) -> direct NAND streaming mode",
            orange_boot::last_analog_report().state.as_str()
        );
    }
    // SAFETY: `NAND_STREAM_CACHE` is owned exclusively by this single-run initializer / `FONT_DATA_SLOT`.
    let nand_cache_ref: &'static RefCell<NandStreamCache> =
        unsafe { &*NAND_STREAM_CACHE.0.get() };

    for cand in &candidates[..cand_count] {
        let name = cand.as_str();
        orange_boot::watchdog_feed();
        let Ok(file) = vol.open(name) else {
            continue;
        };
        let size = file.size();
        if size < 12 {
            log_println!("[FONT] skipping '{}' (too small: {}B)", name, size);
            continue;
        }

        let mut sfnt = [0u8; 4];
        if vol.read_at(&file, 0, &mut sfnt).unwrap_or(0) != 4 || !is_truetype_sfnt(sfnt) {
            log_println!(
                "[FONT] skipping '{}' (unsupported SFNT {:02X}{:02X}{:02X}{:02X})",
                name,
                sfnt[0],
                sfnt[1],
                sfnt[2],
                sfnt[3]
            );
            continue;
        }

        // Preferred path: single-pass stream into uncached AP PSRAM (up to 18 MiB).
        if psram_base_ok && (size as usize) <= PSRAM_FONT_MAX_BYTES {
            log_println!(
                "[FONT] streaming '{}' ({} KiB) -> PSRAM 0x{:08X}...",
                name,
                size / 1024,
                PSRAM_FONT_BASE
            );
            let t0_ms = orange_hal::time::now_ms();
            if let Some(slice) = load_file_to_psram(&vol, &file).await {
                match TtfFont::parse(slice) {
                    Ok(ttf) => {
                        let static_name = unsafe { leak_font_name(name) };
                        let data_ref: &'static FirmwareFontData = unsafe {
                            let slot = &mut *FONT_DATA_SLOT.0.get();
                            slot.write(FirmwareFontData::Psram(slice));
                            slot.assume_init_ref()
                        };
                        let elapsed_ms = orange_hal::time::now_ms().saturating_sub(t0_ms);
                        let kbps = if elapsed_ms > 0 {
                            ((size as u64) * 1000) / (elapsed_ms * 1024)
                        } else {
                            0
                        };
                        log_println!(
                            "[FONT] ready '{}' ({} KiB, {} glyphs, PSRAM, {}ms, {} KiB/s)",
                            static_name,
                            size / 1024,
                            ttf.num_glyphs,
                            elapsed_ms,
                            kbps
                        );
                        return Some(MountedFont {
                            ttf,
                            data: data_ref,
                            name: static_name,
                            size_bytes: size,
                            in_psram: true,
                        });
                    }
                    Err(e) => {
                        log_println!("[FONT] PSRAM parse '{}' failed: {:?}", name, e);
                        continue;
                    }
                }
            }
            log_println!("[FONT] PSRAM copy '{}' failed -> trying NAND stream", name);
        }

        // Direct SPI NAND LittleFS streaming fallback (PSRAM unavailable or file > 18 MiB).
        let src = NandFontSource::new(vol, file, nand_cache_ref);
        orange_boot::watchdog_feed();
        match TtfFont::parse(&src) {
            Ok(ttf) => {
                let static_name = unsafe { leak_font_name(name) };
                let data_ref: &'static FirmwareFontData = unsafe {
                    let slot = &mut *FONT_DATA_SLOT.0.get();
                    slot.write(FirmwareFontData::Nand(src));
                    slot.assume_init_ref()
                };
                log_println!(
                    "[FONT] ready '{}' ({} KiB, {} glyphs, NAND-stream)",
                    static_name,
                    size / 1024,
                    ttf.num_glyphs
                );
                return Some(MountedFont {
                    ttf,
                    data: data_ref,
                    name: static_name,
                    size_bytes: size,
                    in_psram: false,
                });
            }
            Err(e) => {
                log_println!("[FONT] NAND parse '{}' failed: {:?}", name, e);
                vol = src.into_volume();
            }
        }
    }

    log_println!("[FONT] fallback ASCII (no compatible TTF found in nand_font)");
    None
}
