/* Call an o32 entry on a separate, downward-growing stack. */

    .set push
    .set mips32r2
    .set noreorder
    .text
    .p2align 2
    .globl ats2851_loader_call_on_stack
    .type ats2851_loader_call_on_stack, @function
    .ent ats2851_loader_call_on_stack
ats2851_loader_call_on_stack:
    beqz  $a0, .Linvalid
    or    $t0, $a0, $a1
    andi  $t0, $t0, 15        /* Match the RAM planner's alignment. */
    bnez  $t0, .Linvalid
    sltiu $t1, $a1, 16
    bnez  $t1, .Linvalid
    addu  $t0, $a0, $a1       /* New stack top. */
    beqz  $a2, .Linvalid
    sltu  $t1, $t0, $a0
    bnez  $t1, .Linvalid
    addiu $t1, $sp, -16       /* Space to preserve the old stack context. */

    /* Reject overlap with the save frame or current o32 argument area. */
    addiu $t2, $sp, 16
    sltu  $t3, $a0, $t2
    sltu  $t2, $t1, $t0
    and   $t2, $t2, $t3
    bnez  $t2, .Linvalid
    nop

    move  $sp, $t1
    sw    $ra, 12($sp)
    sw    $gp, 8($sp)
    sw    $s0, 4($sp)
    move  $s0, $sp
    addiu $sp, $t0, -16       /* Give the callee all four o32 argument slots. */
    move  $t9, $a2
    jalr  $t9
    move  $a0, $a3

    move  $sp, $s0
    lw    $ra, 12($sp)
    lw    $gp, 8($sp)
    lw    $s0, 4($sp)
    jr    $ra
    addiu $sp, $sp, 16
.Linvalid:
    jr    $ra
    addiu $v0, $zero, -1
    .end ats2851_loader_call_on_stack
    .size ats2851_loader_call_on_stack, .-ats2851_loader_call_on_stack
    .set pop
