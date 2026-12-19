/*
 * OrangeBootMux Linker Script (4 KiB @ 0x10A90000 inside 1.0.8.13 /dev/ap)
 *
 * Zero .data / .bss, zero dependencies.
 * ITCM-resident NOR latch burner is copied to 0x00100000 ONLY on the one-shot Trial path.
 */

ENTRY(_mux_entry)

MEMORY
{
    MUX_FLASH (rx)  : ORIGIN = 0x10A90000, LENGTH = 0x00001000
    MUX_ITCM  (rwx) : ORIGIN = 0x00100000, LENGTH = 0x00001000
}

SECTIONS
{
    .mux_entry 0x10A90000 : ALIGN(4)
    {
        KEEP(*(.mux_entry))
        KEEP(*(.mux_entry.*))
    } > MUX_FLASH

    .mux_post_confirm 0x10A90100 : ALIGN(4)
    {
        KEEP(*(.mux_post_confirm))
        KEEP(*(.mux_post_confirm.*))
    } > MUX_FLASH

    .mux_diag_osver 0x10A90200 : ALIGN(4)
    {
        KEEP(*(.mux_diag_osver))
        KEEP(*(.mux_diag_osver.*))
    } > MUX_FLASH

    .text : ALIGN(4)
    {
        *(.text .text.*)
        *(.rodata .rodata.*)
        . = ALIGN(4);
    } > MUX_FLASH

    . = ALIGN(4);
    __siitcm_mux = LOADADDR(.itcm_mux);

    .itcm_mux : ALIGN(4)
    {
        __sitcm_mux = .;
        KEEP(*(.itcm_mux .itcm_mux.*))
        . = ALIGN(4);
        __eitcm_mux = .;
    } > MUX_ITCM AT > MUX_FLASH

    /DISCARD/ :
    {
        *(.ARM.exidx*)
        *(.ARM.extab*)
        *(.eh_frame*)
    }
}
