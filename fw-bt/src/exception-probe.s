.set push
.set mips32r2
.set nomips16
.set noreorder
.set noat

.section .text.ats2851_exception,"ax",@progbits
.balign 4096
.Lvector_base:
    .space 0x180
.Lgeneral_exception:
    /* The diagnostic only installs this vector with maskable IRQs off. */
    mfc0    $k0, $13, 0
    mfc0    $k1, $14, 0
    mtc0    $t7, $14, 0
    ehb
    eret

.globl ats2851_probe_exception
.type ats2851_probe_exception,@function
ats2851_probe_exception:
    beqz    $a0, .Lbad_argument
    andi    $t0, $a0, 3
    bnez    $t0, .Lbad_argument
    nop

    mfc0    $t0, $12, 0
    andi    $t6, $t0, 0x1e       /* Kernel mode, with EXL and ERL clear. */
    bnez    $t6, .Lbad_context
    nop
    mfc0    $t6, $12, 2
    andi    $t6, $t6, 0xf3cf     /* ESS, PSS and CSS must all be zero. */
    bnez    $t6, .Lbad_context
    nop

    lui     $t3, 0x0040          /* Status.BEV must be set to write EBase. */
    or      $t4, $t0, $t3
    addiu   $t5, $zero, -2
    and     $t4, $t4, $t5        /* Keep maskable IRQs disabled throughout. */
    mtc0    $t4, $12, 0
    ehb
    mfc0    $t1, $15, 1
    mfc0    $t2, $14, 0

    lui     $t5, %hi(.Lvector_base)
    addiu   $t5, $t5, %lo(.Lvector_base)
    mtc0    $t5, $15, 1
    ehb
    mfc0    $t6, $15, 1
    ins     $t6, $zero, 0, 12    /* Ignore read-only CPU number. */
    bne     $t6, $t5, .Lrestore
    addiu   $v0, $zero, 3

    move    $t8, $k0
    move    $t9, $k1
    move    $k0, $zero
    move    $k1, $zero
    lui     $t7, %hi(.Lresume)
    addiu   $t7, $t7, %lo(.Lresume)
    xor     $t6, $t4, $t3        /* Use the normal vector with IRQs masked. */
    mtc0    $t6, $12, 0
    ehb
.Ltrap:
    break   0
.Lresume:
    move    $a1, $k0             /* Cause and EPC sampled by the vector. */
    move    $a2, $k1
    move    $k0, $t8
    move    $k1, $t9
    lui     $a3, %hi(.Ltrap)
    addiu   $a3, $a3, %lo(.Ltrap)
    addiu   $v0, $zero, 4
    bne     $a2, $a3, .Lrestore
    nop
    bltz    $a1, .Lrestore      /* Cause.BD must be clear. */
    andi    $t6, $a1, 0x7c
    xori    $t6, $t6, 0x24      /* Cause.ExcCode == Breakpoint (9). */
    movz    $v0, $zero, $t6

.Lrestore:
    mtc0    $t4, $12, 0
    ehb
    ins     $t1, $zero, 0, 12
    mtc0    $t1, $15, 1
    mtc0    $t2, $14, 0
    ehb
    mtc0    $t0, $12, 0
    ehb

    addiu   $t6, $zero, 3
    beq     $v0, $t6, .Lreturn
    addiu   $t6, $zero, 1
    sw      $t6,  0($a0)        /* Version, cause, EPC, trap and vector base. */
    sw      $a1,  4($a0)
    sw      $a2,  8($a0)
    sw      $a3, 12($a0)
    sw      $t5, 16($a0)
.Lreturn:
    jr      $ra
    nop

.Lbad_argument:
    jr      $ra
    addiu   $v0, $zero, 1
.Lbad_context:
    jr      $ra
    addiu   $v0, $zero, 2
.size ats2851_probe_exception, .-ats2851_probe_exception
.set pop
