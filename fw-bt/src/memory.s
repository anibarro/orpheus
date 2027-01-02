/* o32 memory routines for little-endian MIPS32r2. Share the forward path between
   memcpy and memmove. Copy backward only if the destination starts
   within the source range. */

    .set push
    .set mips32r2
    .set noreorder
    .pushsection .text.ats2851_copy,"ax",@progbits
    .p2align 2
    .globl memmove
    .type memmove, @function
    .ent memmove
memmove:
    subu  $t0, $a0, $a1
    beqz  $t0, .Lmemmove_return
    move  $v0, $a0
    sltu  $t1, $t0, $a2
    beqz  $t1, .Lforward
    xor   $t0, $a0, $a1
    addu  $a0, $a0, $a2
    addu  $a1, $a1, $a2
    /* Pointers are one past the end. Align the end before copying words. */
    andi  $t0, $t0, 3
    bnez  $t0, .Lbackward_bytes
    andi  $t0, $a0, 3
    sltu  $t1, $a2, $t0
    bnez  $t1, .Lbackward_bytes
    subu  $t2, $a2, $t0
    beqz  $t0, .Lbackward_words
    move  $a2, $t2
.Lbackward_align:
    lbu   $t1, -1($a1)
    addiu $a1, $a1, -1
    sb    $t1, -1($a0)
    addiu $t0, $t0, -1
    bnez  $t0, .Lbackward_align
    addiu $a0, $a0, -1
.Lbackward_words:
    srl   $t0, $a2, 2
    beqz  $t0, .Lbackward_bytes
    andi  $a2, $a2, 3
.Lbackward_word:
    lw    $t1, -4($a1)
    addiu $a1, $a1, -4
    sw    $t1, -4($a0)
    addiu $t0, $t0, -1
    bnez  $t0, .Lbackward_word
    addiu $a0, $a0, -4
.Lbackward_bytes:
    beqz  $a2, .Lmemmove_return
    nop
.Lbackward_byte:
    lbu   $t1, -1($a1)
    addiu $a1, $a1, -1
    sb    $t1, -1($a0)
    addiu $a2, $a2, -1
    bnez  $a2, .Lbackward_byte
    addiu $a0, $a0, -1
.Lmemmove_return:
    jr    $ra
    nop
    .end memmove
    .size memmove, .-memmove

    .globl memcpy
    .type memcpy, @function
    .ent memcpy
memcpy:
    move  $v0, $a0
.Lforward:
    sltiu $t0, $a2, 4
    bnez  $t0, .Lforward_bytes
    subu  $t0, $zero, $a0
    /* Align the destination with at most three byte stores. */
    andi  $t0, $t0, 3
    beqz  $t0, .Lforward_words
    subu  $a2, $a2, $t0
.Lforward_align:
    lbu   $t1, 0($a1)
    addiu $a1, $a1, 1
    sb    $t1, 0($a0)
    addiu $t0, $t0, -1
    bnez  $t0, .Lforward_align
    addiu $a0, $a0, 1
.Lforward_words:
    srl   $t0, $a2, 2
    beqz  $t0, .Lforward_bytes
    andi  $a2, $a2, 3
    andi  $t2, $a1, 3
    bnez  $t2, .Lforward_unaligned_word
    nop
.Lforward_aligned_word:
    lw    $t1, 0($a1)
    addiu $a1, $a1, 4
    sw    $t1, 0($a0)
    addiu $t0, $t0, -1
    bnez  $t0, .Lforward_aligned_word
    addiu $a0, $a0, 4
    b     .Lforward_bytes
    nop
.Lforward_unaligned_word:
    /* Both load addresses are within this full four-byte group. */
    lwl   $t1, 3($a1)
    lwr   $t1, 0($a1)
    addiu $a1, $a1, 4
    sw    $t1, 0($a0)
    addiu $t0, $t0, -1
    bnez  $t0, .Lforward_unaligned_word
    addiu $a0, $a0, 4
.Lforward_bytes:
    beqz  $a2, .Lmemcpy_return
    nop
.Lforward_byte:
    lbu   $t1, 0($a1)
    addiu $a1, $a1, 1
    sb    $t1, 0($a0)
    addiu $a2, $a2, -1
    bnez  $a2, .Lforward_byte
    addiu $a0, $a0, 1
.Lmemcpy_return:
    jr    $ra
    nop
    .end memcpy
    .size memcpy, .-memcpy
    .popsection

    .pushsection .text.ats2851_fill,"ax",@progbits
    .p2align 2
    .globl memset
    .type memset, @function
    .ent memset
memset:
    move  $v0, $a0
    sltiu $t0, $a2, 4
    bnez  $t0, .Lfill_bytes
    subu  $t0, $zero, $a0
    andi  $t0, $t0, 3
    beqz  $t0, .Lfill_words
    subu  $a2, $a2, $t0
.Lfill_align:
    sb    $a1, 0($a0)
    addiu $t0, $t0, -1
    bnez  $t0, .Lfill_align
    addiu $a0, $a0, 1
.Lfill_words:
    srl   $t0, $a2, 2
    beqz  $t0, .Lfill_bytes
    andi  $a2, $a2, 3
    /* Replicate the low byte into all four byte lanes. */
    andi  $t1, $a1, 255
    ins   $t1, $t1, 8, 8
    ins   $t1, $t1, 16, 16
.Lfill_word:
    sw    $t1, 0($a0)
    addiu $t0, $t0, -1
    bnez  $t0, .Lfill_word
    addiu $a0, $a0, 4
.Lfill_bytes:
    beqz  $a2, .Lfill_return
    nop
.Lfill_byte:
    sb    $a1, 0($a0)
    addiu $a2, $a2, -1
    bnez  $a2, .Lfill_byte
    addiu $a0, $a0, 1
.Lfill_return:
    jr    $ra
    nop
    .end memset
    .size memset, .-memset
    .popsection
    .set pop
