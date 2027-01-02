/* Map the flat image from stdin and call the freestanding C harness.
   These syscalls belong to the Linux o32 test runner under QEMU user mode. */

    .set noreorder
    .text
    .globl _start

    .macro address reg, symbol
    lui   \reg, %hi(\symbol)
    addiu \reg, \reg, %lo(\symbol)
    .endm

    .macro map base, size
    address $a0, \base
    address $a1, \size
    li    $a2, 3             /* PROT_READ | PROT_WRITE */
    li    $a3, 0x812         /* MAP_PRIVATE | MAP_FIXED | MAP_ANONYMOUS */
    li    $t0, -1
    sw    $t0, 16($sp)
    sw    $zero, 20($sp)
    li    $v0, 4210          /* mmap2 */
    syscall
    bnez  $a3, .Lmap_error
    nop
    address $t0, \base
    bne   $v0, $t0, .Lmap_error
    nop
    .endm

_start:
    addiu $sp, $sp, -32
    map   image_base, image_window
#ifdef XIP
    map   ram_base, ram_window
    map   journal_base, journal_window
    map   journal_staging, journal_window
#endif

    address $s0, image_base
    address $s1, image_size
    jal   .Lread_blob
    nop
#ifdef XIP
    address $s0, journal_staging
    address $s1, journal_size
    jal   .Lread_blob
    nop
    address $a0, journal_base
    address $a1, journal_window
    li    $a2, 7             /* RAM companion can execute. */
    li    $v0, 4125          /* mprotect */
    syscall
    bnez  $a3, .Lprotect_error
    nop
#endif

    address $a0, image_base
    address $a1, image_window
#ifdef XIP
    li    $a2, 5             /* PROT_READ | PROT_EXEC */
#else
    li    $a2, 7             /* PROT_READ | PROT_WRITE | PROT_EXEC */
#endif
    li    $v0, 4125          /* mprotect */
    syscall
    bnez  $a3, .Lprotect_error
    nop
    jal   runtime_check
    nop
    bnez  $v0, .Lexit
    move  $a0, $v0

    li    $a0, 1             /* Report the little-endian stack watermark. */
    address $a1, runtime_stack_used
    li    $a2, 4
    li    $v0, 4004          /* write */
    syscall
    bnez  $a3, .Lreport_error
    nop
    li    $t0, 4
    beq   $v0, $t0, .Lexit
    move  $a0, $zero
.Lreport_error:
    b     .Lexit
    li    $a0, 203
.Lmap_error:
    b     .Lexit
    li    $a0, 200
.Lread_error:
    b     .Lexit
    li    $a0, 201
.Lprotect_error:
    li    $a0, 202
.Lexit:
    li    $v0, 4001          /* exit */
    syscall

.Lread_blob:
    move  $a0, $zero
    move  $a1, $s0
    move  $a2, $s1
    li    $v0, 4003          /* read */
    syscall
    bnez  $a3, .Lread_error
    nop
    blez  $v0, .Lread_error
    nop
    addu  $s0, $s0, $v0
    subu  $s1, $s1, $v0
    bnez  $s1, .Lread_blob
    nop
    jr    $ra
    nop

#ifdef XIP
    .globl nor_xip_protect
    .type nor_xip_protect, @function
nor_xip_protect:
    move  $a2, $a0          /* PROT_NONE or PROT_READ | PROT_EXEC. */
    address $a0, image_base
    address $a1, image_window
    li    $v0, 4125
    syscall
    jr    $ra
    move  $v0, $a3
    .size nor_xip_protect, .-nor_xip_protect
#endif
