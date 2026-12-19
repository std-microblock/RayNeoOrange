/*
 * BEST1700 AP (Cortex-M55) Linker Script for RayNeoOrange OS (Real-Silicon Ready)
 *
 * Memory layout verified against RayNeo iO BOOT2 (1.0.7.22 / 1.0.8.13) & best1700-ap.repl:
 *   NOR XIP (cached)   : 0x10190000 .. 0x10B7FFFF (9.9 MiB AP partition; even larger on 1.0.8.13)
 *   NOR (uncached view): 0x30190000 .. 0x30B7FFFF
 *   ITCM               : 0x00100000 .. 0x001FFFFF (1 MiB, zero-wait-state; holds analog_boot & NOR ops)
 *   DTCM (AP uncached) : 0x20100500 .. 0x202DFFFF (~1.9 MiB .data/.bss/stack)
 *   Persistent RAM log : 0x202E0000 .. 0x202E5FFF (survives warm chip reset & rollback)
 *   PSRAM (AP region)  : 0x1A100000 .. 0x1B5FFFFF (~21 MiB large buffers)
 */

ENTRY(_bes_header_entry)

/* Weak default IRQ bindings (override in any crate via #[unsafe(no_mangle)] pub extern "C" fn ...) */
PROVIDE(orange_irq_systick = _orange_default_irq);
PROVIDE(orange_irq_pin_router = _orange_default_irq);
PROVIDE(orange_irq_watchdog = _orange_watchdog_irq);
PROVIDE(orange_irq_display = _orange_default_irq);
PROVIDE(orange_irq_gpu = _orange_default_irq);
PROVIDE(orange_irq_i2c0 = _orange_default_irq);
PROVIDE(orange_irq_i2c1 = _orange_default_irq);
PROVIDE(orange_irq_i2c2 = _orange_default_irq);
PROVIDE(orange_irq_uart0 = _orange_default_irq);
PROVIDE(orange_irq_slow_timer1 = _orange_default_irq);
PROVIDE(orange_irq_fast_timer1 = _orange_default_irq);
PROVIDE(orange_irq_audio_rx = _orange_default_irq);
PROVIDE(orange_irq_audio_done = _orange_default_irq);
PROVIDE(orange_irq_bt_tx_done = _orange_default_irq);
PROVIDE(orange_irq_bt_aux_tx_done = _orange_default_irq);
PROVIDE(orange_irq_bt_rx_ready = _orange_default_irq);

MEMORY
{
    FLASH (rx)  : ORIGIN = 0x10190000, LENGTH = 0x009EFFE0
    ITCM  (rwx) : ORIGIN = 0x00100000, LENGTH = 0x00100000
    DTCM  (rwx) : ORIGIN = 0x20100500, LENGTH = 0x001DFB00
    PSRAM (rw)  : ORIGIN = 0x1A100000, LENGTH = 0x01500000
}

/* Initial Main Stack Pointer at top of usable DTCM (below persistent 0x202E0000 log) */
_stack_top   = 0x202E0000;
_stack_limit = 0x202D0000; /* 64 KiB MSP stack */

SECTIONS
{
    /* BES v5 header + entry trampoline MUST sit at offset 0x0000 of FLASH */
    .bes_header 0x10190000 : ALIGN(4)
    {
        KEEP(*(.bes_header))
        KEEP(*(.bes_header.*))
    } > FLASH

    /* Cortex-M55 Vector Table: 1024-byte aligned (16 system + 128 external = 576 B) */
    .vector_table : ALIGN(1024)
    {
        __vector_table = .;
        KEEP(*(.vector_table))
        KEEP(*(.vector_table.*))
    } > FLASH

    .text : ALIGN(4)
    {
        *(.text .text.*)
        *(.rodata .rodata.*)
        . = ALIGN(4);
    } > FLASH

    /* Optional embedded vendor BT radio core firmware blob (copied to 0x68400000 at BT init) */
    .bt_radio : ALIGN(16)
    {
        KEEP(*(.bt_radio .bt_radio.*))
        . = ALIGN(16);
    } > FLASH

    /* Build info block referenced by BES header +0x0C (uncached alias +0x20000000) */
    .build_info : ALIGN(4)
    {
        __build_info_xip = .;
        KEEP(*(.build_info))
        . = ALIGN(4);
    } > FLASH

    __build_info_uncached = __build_info_xip + 0x20000000;

    .ARM.exidx : ALIGN(4)
    {
        *(.ARM.exidx* .gnu.linkonce.armexidx.*)
    } > FLASH

    . = ALIGN(4);
    __siitcm = LOADADDR(.itcm);

    /* ITCM-resident code (analog_boot, PSRAM calibration, NOR flash ops) */
    .itcm : ALIGN(4)
    {
        __sitcm = .;
        *(.itcm .itcm.*)
        . = ALIGN(4);
        __eitcm = .;
    } > ITCM AT > FLASH

    . = ALIGN(4);
    __sidata = LOADADDR(.data);

    .data : ALIGN(4)
    {
        __sdata = .;
        *(.data .data.*)
        . = ALIGN(4);
        __edata = .;
    } > DTCM AT > FLASH

    .bss (NOLOAD) : ALIGN(4)
    {
        __sbss = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(4);
        __ebss = .;
    } > DTCM

    .psram (NOLOAD) : ALIGN(16)
    {
        __spsram = .;
        *(.psram .psram.*)
        . = ALIGN(16);
        __epsram = .;
    } > PSRAM

    /DISCARD/ :
    {
        *(.ARM.extab*)
        *(.eh_frame*)
    }
}

ASSERT(__ebss <= _stack_limit, "DTCM .bss overlaps 64 KiB MSP stack!");
