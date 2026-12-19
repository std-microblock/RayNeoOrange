//! Static DTCM GPU glyph/mask buffers and boot-time offline CJK TrueType font loader.
//!
//! # Static DTCM Buffers (64-byte DMA aligned, `.bss` zero-initialized)
//! - [`GLYPH_ATLAS`]: `GlyphAtlas<512, 256, 256>` (~146 KiB `A8` LRU glyph atlas)
//! - [`MASK_TEXTURES`]: [`GpuMaskTextures`] (~4.2 KiB pre-baked `L8` radial dimming & edge-fade ramps)
//!
//! # Safe Offline Font Mount Order
//! 1. Verify SPI NAND is online (`nand_ok`, JEDEC `[C8, 81, C8]`), load Block 0 [`NandBbt`],
//!    and mount read-only LittleFS v2 [`LfsVolume`] over `nand_font` (`BbtPartition::Font`).
//! 2. Probe candidates in priority order:
//!    `"SourceHanSansCN_Regular.ttf"` -> `"sh_sans_cn_reg_sub.ttf"` -> `"RobotoCondensed-Light.ttf"`.
//! 3. Runtime-probe uncached PSRAM (`0x3A10_0000`, write/readback `0xA55A_5AA5`, restore):
//!    - If probe passes AND file size `<= 12 MiB`, stream-read the TTF into uncached PSRAM
//!      (feeding the SP805 watchdog and yielding periodically so BLE stays responsive) and parse
//!      as `&'static [u8]` for zero-latency CJK glyph rasterization!
//!    - Otherwise stream directly through [`NandFontSource`] implementing [`FontData`].
//! 4. If `nand_font` is absent or unformatted (e.g. headless Renode without `--fonts`), stay
//!    gracefully on `None` (`GlyphAtlas` crisp ASCII fallback) without ever panicking.

use core::cell::{RefCell, UnsafeCell};
use core::mem::MaybeUninit;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::yield_now;
use orange_font::{FontData, GlyphAtlas, TtfFont};
use orange_gpu::{SourceDesc, to_gpu_bus_addr};
use orange_gpu_backend::GpuMaskTextures;
use orange_hal::log_println;
use orange_pac::mem;
use orange_storage::{
    LfsFile, LfsVolume, NandBbt, NandFlash, NandPartitionReader, ReadOnly,
};

/// Uncached AP PSRAM base address (`0x1A10_0000 + 0x2000_0000 = 0x3A10_0000`, MPU region 11).
const PSRAM_FONT_BASE: u32 = mem::PSRAM_AP_BASE + mem::PSRAM_UNCACHED_OFFSET;

/// Maximum TTF file size copied into uncached AP PSRAM (`12 MiB`, inside the 21 MiB AP window).
const PSRAM_FONT_MAX_BYTES: usize = 12 * 1024 * 1024;

/// Streaming copy chunk size into uncached PSRAM (4 KiB = 2 SPI NAND pages).
const PSRAM_COPY_CHUNK: usize = 4096;

/// Watchdog feed & Embassy cooperative yield cadence while streaming TTF into PSRAM (64 KiB).
const PSRAM_YIELD_INTERVAL_BYTES: usize = 64 * 1024;

/// Single-chunk RAM read cache size for direct SPI NAND streaming fallback.
const NAND_STREAM_CACHE_BYTES: usize = 2048;

/// Offline font filenames probed inside the `nand_font` LittleFS partition in priority order.
const FONT_CANDIDATES: [&str; 3] = [
    "SourceHanSansCN_Regular.ttf",
    "sh_sans_cn_reg_sub.ttf",
    "RobotoCondensed-Light.ttf",
];

// ============================================================================
// Static 64-Byte Aligned DTCM Graphics Buffers (`.bss`, zero flash footprint)
// ============================================================================

#[repr(C, align(64))]
struct StaticGlyphAtlas(UnsafeCell<GlyphAtlas<512, 256, 256>>);
// SAFETY: Exclusive `&'static mut` ownership is handed out at most once via `GRAPHICS_TAKEN`.
unsafe impl Sync for StaticGlyphAtlas {}

#[repr(C, align(64))]
struct StaticMaskTextures(UnsafeCell<GpuMaskTextures>);
// SAFETY: Populated once during single-threaded display init before GC265 reads them.
unsafe impl Sync for StaticMaskTextures {}

static GLYPH_ATLAS: StaticGlyphAtlas = StaticGlyphAtlas(UnsafeCell::new(GlyphAtlas::new()));
static MASK_TEXTURES: StaticMaskTextures = StaticMaskTextures(UnsafeCell::new(GpuMaskTextures::new()));
static GRAPHICS_TAKEN: AtomicBool = AtomicBool::new(false);

/// Owned handle to the static DTCM `A8` glyph atlas and pre-baked `L8` overlay textures.
pub struct GraphicsBuffers {
    pub atlas: &'static mut GlyphAtlas<512, 256, 256>,
    pub atlas_bus_addr: u32,
    pub radial_mask_src: SourceDesc,
    pub edge_fade_src: SourceDesc,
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
    })
}

// ============================================================================
// Unified Streaming / PSRAM FontData Source
// ============================================================================

struct NandStreamCache {
    valid_start: usize,
    valid_len: usize,
    buf: [u8; NAND_STREAM_CACHE_BYTES],
}

impl NandStreamCache {
    const fn new() -> Self {
        Self {
            valid_start: 0,
            valid_len: 0,
            buf: [0u8; NAND_STREAM_CACHE_BYTES],
        }
    }
}

/// Streaming [`FontData`] adapter over an open SPI NAND LittleFS file with a 2 KiB page cache.
pub struct NandFontSource {
    vol: LfsVolume<NandPartitionReader<'static, ReadOnly>>,
    file: LfsFile,
    cache: RefCell<NandStreamCache>,
}

impl NandFontSource {
    fn new(vol: LfsVolume<NandPartitionReader<'static, ReadOnly>>, file: LfsFile) -> Self {
        Self {
            vol,
            file,
            cache: RefCell::new(NandStreamCache::new()),
        }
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

            // Fast path: serve from the 2 KiB page-aligned RAM cache window.
            let mut cache = self.cache.borrow_mut();
            let cache_end = cache.valid_start + cache.valid_len;
            if cache.valid_len > 0 && cur >= cache.valid_start && cur < cache_end {
                let rel = cur - cache.valid_start;
                let take = (cache_end - cur).min(rem);
                out[done..done + take].copy_from_slice(&cache.buf[rel..rel + take]);
                done += take;
                continue;
            }

            // Large unaligned read (> 2 KiB): read directly into caller buffer.
            if rem >= NAND_STREAM_CACHE_BYTES {
                drop(cache);
                match self.vol.read_at(&self.file, cur as u32, &mut out[done..done + rem]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        done += n;
                        continue;
                    }
                }
            }

            // Refill 2 KiB page-aligned cache window from SPI NAND LittleFS.
            let aligned = cur & !(NAND_STREAM_CACHE_BYTES - 1);
            let read_len = NAND_STREAM_CACHE_BYTES.min(total - aligned);
            match self
                .vol
                .read_at(&self.file, aligned as u32, &mut cache.buf[..read_len])
            {
                Ok(n) if n > 0 => {
                    cache.valid_start = aligned;
                    cache.valid_len = n;
                }
                _ => {
                    cache.valid_len = 0;
                    break;
                }
            }
        }

        done
    }
}

/// Concrete firmware [`FontData`] source (single monomorphization for [`Gc265Backend`]).
pub enum FirmwareFontData {
    /// Full TTF file cached in uncached AP PSRAM (`0x3A10_0000..`) for zero-latency access.
    Psram(&'static [u8]),
    /// Direct streaming over SPI NAND LittleFS when PSRAM is unavailable or font > 12 MiB.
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

// Static `.bss` holders so neither `NandBbt` (~1.8 KiB) nor `NandFontSource` (~2.1 KiB)
// ever occupies the 32 KiB Cortex-M55 stack or duplicates inside Embassy task arenas.
static NAND_FLASH: NandFlash<ReadOnly> = NandFlash::new();

struct StaticBbt(UnsafeCell<MaybeUninit<NandBbt>>);
unsafe impl Sync for StaticBbt {}

struct StaticFontData(UnsafeCell<MaybeUninit<FirmwareFontData>>);
unsafe impl Sync for StaticFontData {}

static NAND_BBT_SLOT: StaticBbt = StaticBbt(UnsafeCell::new(MaybeUninit::uninit()));
static FONT_DATA_SLOT: StaticFontData = StaticFontData(UnsafeCell::new(MaybeUninit::uninit()));
static FONT_MOUNT_RAN: AtomicBool = AtomicBool::new(false);

/// Successfully mounted offline TrueType font handle.
pub struct MountedFont {
    pub ttf: TtfFont,
    pub data: &'static FirmwareFontData,
    pub name: &'static str,
    pub size_bytes: u32,
    pub in_psram: bool,
}

/// Runtime-probe uncached AP PSRAM (`0x3A10_0000`) with a reversible test pattern.
fn probe_uncached_psram() -> bool {
    const PAT0: u32 = 0xA55A_5AA5;
    const PAT1: u32 = !PAT0;

    unsafe {
        let p0 = PSRAM_FONT_BASE as *mut u32;
        let p1 = (PSRAM_FONT_BASE + 4) as *mut u32;
        let orig0 = read_volatile(p0);
        let orig1 = read_volatile(p1);

        write_volatile(p0, PAT0);
        write_volatile(p1, PAT1);
        cortex_m::asm::dsb();

        let got0 = read_volatile(p0);
        let got1 = read_volatile(p1);

        write_volatile(p0, orig0);
        write_volatile(p1, orig1);
        cortex_m::asm::dsb();

        got0 == PAT0 && got1 == PAT1
    }
}

/// Check if the 4-byte SFNT header indicates a TrueType (`glyf`) outline font.
#[inline]
fn is_truetype_sfnt(hdr: [u8; 4]) -> bool {
    let tag = u32::from_be_bytes(hdr);
    tag == 0x0001_0000 || tag == 0x7472_7565 // 0x00010000 or 'true'
}

/// Stream a LittleFS font file into uncached AP PSRAM (`0x3A10_0000..`), feeding the SP805
/// watchdog and yielding cooperatively every 64 KiB so BLE diagnostics remain responsive.
async fn load_file_to_psram(
    vol: &LfsVolume<NandPartitionReader<'static, ReadOnly>>,
    file: &LfsFile,
) -> Option<&'static [u8]> {
    let size = file.size() as usize;
    if size < 12 || size > PSRAM_FONT_MAX_BYTES {
        return None;
    }

    // SAFETY: `probe_uncached_psram()` passed, `0x3A10_0000..0x3AD0_0000` is mapped RW Normal NC
    // in MPU region 11 inside AP's 21 MiB PSRAM window, and `mount_offline_font` runs once.
    let dst = unsafe { core::slice::from_raw_parts_mut(PSRAM_FONT_BASE as *mut u8, size) };
    let mut off = 0usize;
    let mut since_yield = 0usize;

    while off < size {
        let chunk_len = PSRAM_COPY_CHUNK.min(size - off);
        match vol.read_at(file, off as u32, &mut dst[off..off + chunk_len]) {
            Ok(0) | Err(_) => return None,
            Ok(n) => {
                off += n;
                since_yield += n;
                if since_yield >= PSRAM_YIELD_INTERVAL_BYTES {
                    since_yield = 0;
                    orange_boot::watchdog_feed();
                    yield_now().await;
                }
            }
        }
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

    let psram_ok = probe_uncached_psram();

    for &name in &FONT_CANDIDATES {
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

        // Preferred path: copy TTF into uncached PSRAM for zero-latency glyph rasterization.
        if psram_ok && (size as usize) <= PSRAM_FONT_MAX_BYTES {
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
                        let data_ref: &'static FirmwareFontData = unsafe {
                            let slot = &mut *FONT_DATA_SLOT.0.get();
                            slot.write(FirmwareFontData::Psram(slice));
                            slot.assume_init_ref()
                        };
                        let elapsed_ms = orange_hal::time::now_ms().saturating_sub(t0_ms);
                        log_println!(
                            "[FONT] ready '{}' ({} KiB, {} glyphs, PSRAM, {}ms)",
                            name,
                            size / 1024,
                            ttf.num_glyphs,
                            elapsed_ms
                        );
                        return Some(MountedFont {
                            ttf,
                            data: data_ref,
                            name,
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

        // Direct SPI NAND LittleFS streaming fallback (PSRAM unavailable or file > 12 MiB).
        let src = NandFontSource::new(vol, file);
        orange_boot::watchdog_feed();
        match TtfFont::parse(&src) {
            Ok(ttf) => {
                let data_ref: &'static FirmwareFontData = unsafe {
                    let slot = &mut *FONT_DATA_SLOT.0.get();
                    slot.write(FirmwareFontData::Nand(src));
                    slot.assume_init_ref()
                };
                log_println!(
                    "[FONT] ready '{}' ({} KiB, {} glyphs, NAND-stream)",
                    name,
                    size / 1024,
                    ttf.num_glyphs
                );
                return Some(MountedFont {
                    ttf,
                    data: data_ref,
                    name,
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
