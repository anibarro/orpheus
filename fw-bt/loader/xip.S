/* Initialize the split image's writable segment and return the o32 API. */

    .set push
    .set mips32r2
    .set noreorder
    .section .text.ats2851_xip_start,"ax",@progbits
    .p2align 2
    .globl ats2851_xip_start
    .type ats2851_xip_start, @function
    .ent ats2851_xip_start
ats2851_xip_start:
    lui   $t0, %hi(__ats2851_xip_ram_base)
    addiu $t0, $t0, %lo(__ats2851_xip_ram_base)
    lui   $t1, %hi(__ats2851_xip_copy_source)
    addiu $t1, $t1, %lo(__ats2851_xip_copy_source)
    lui   $t2, %hi(__ats2851_xip_copy_end)
    addiu $t2, $t2, %lo(__ats2851_xip_copy_end)
    beq   $t0, $t2, .Lxip_bss
    nop
.Lxip_copy:
    lbu   $t3, 0($t1)
    addiu $t1, $t1, 1
    sb    $t3, 0($t0)
    addiu $t0, $t0, 1
    bne   $t0, $t2, .Lxip_copy
    nop
.Lxip_bss:
    lui   $t2, %hi(__ats2851_xip_ram_end)
    addiu $t2, $t2, %lo(__ats2851_xip_ram_end)
    beq   $t0, $t2, .Lxip_call
    nop
.Lxip_clear:
    sb    $zero, 0($t0)
    addiu $t0, $t0, 1
    bne   $t0, $t2, .Lxip_clear
    nop
.Lxip_call:
    sync
    lui   $t9, %hi(ats2851_module_api)
    addiu $t9, $t9, %lo(ats2851_module_api)
    jr    $t9
    nop
    .end ats2851_xip_start
    .size ats2851_xip_start, .-ats2851_xip_start
    .set pop
