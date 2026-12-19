/*
 * BEST1700 AP (Cortex-M55) Linker Script for RayNeoOrange OS — Dual-Payload 1.0.8.13 Mux Build
 *
 * Packed behind Stock Strix OS 1.0.8.13 (`0x10190000..0x10A82768`) and `OrangeBootMux`
 * (`0x10A90000..0x10A91FFF`, 8 KiB sector) inside the 12,032 KiB 1.0.8.13 `/dev/ap` partition:
 *   NOR XIP (cached)   : 0x10A92000 .. 0x10B4FFFF (760 KiB RayNeoOrange Fast-OTA slot, 8 KiB aligned)
 *   BTRD Static Radio  : 0x30B50000 .. 0x30BEFFFF (640 KiB static BT radio blob, never erased by Fast OTA)
 *   Trial Latch Sector : 0x30BF0000 .. 0x30BF1FFF (8 KiB dual-chip sector, burned 1->0 before entry)
 *   BES v5 Footer Sect : 0x30BF2000 .. 0x30BF3FFF (8 KiB isolated sector, never erased by Fast OTA)
 *   ITCM               : 0x00100000 .. 0x001FFFFF (1 MiB zero-wait-state; analog_boot & NOR ops)
 *   DTCM (AP uncached) : 0x20100500 .. 0x202DFFFF (~1.9 MiB .data/.bss/stack + 512 KiB Fast OTA staging)
 *   Persistent RAM log : 0x202E0000 .. 0x202E5FFF (survives warm chip reset & Stock fallback)
 *   PSRAM (AP region)  : 0x1A100000 .. 0x1B5FFFFF (~21 MiB large buffers)
 */

ENTRY(_bes_header_entry)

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
    FLASH (rx)  : ORIGIN = 0x10A92000, LENGTH = 0x000BE000
    ITCM  (rwx) : ORIGIN = 0x00100000, LENGTH = 0x00100000
    DTCM  (rwx) : ORIGIN = 0x20100500, LENGTH = 0x001DFB00
    PSRAM (rw)  : ORIGIN = 0x1A100000, LENGTH = 0x01500000
}

_stack_top   = 0x202E0000;
_stack_limit = 0x202D0000; /* 64 KiB MSP stack */

SECTIONS
{
    .bes_header 0x10A92000 : ALIGN(4)
    {
        KEEP(*(.bes_header))
        KEEP(*(.bes_header.*))
    } > FLASH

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

    .bt_radio : ALIGN(16)
    {
        KEEP(*(.bt_radio .bt_radio.*))
        . = ALIGN(16);
    } > FLASH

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
