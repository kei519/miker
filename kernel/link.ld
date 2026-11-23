SECTIONS {
    . = ALIGN(4096);
    PROVIDE(_kernel_start = .);

    .text : { *(.text*) }

    . = ALIGN(4096);
    .rodata : { *(.rodata*) }

    . = ALIGN(4096);
    .data : { *(.data*) }
    .bss : { *(.bss*) }

    . = ALIGN(4096);
    PROVIDE(_kernel_end = .);
}
