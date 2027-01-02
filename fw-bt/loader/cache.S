/* Publish code written by this CPU through the same executable alias. */

    .set push
    .set mips32r2
    .set noreorder
    .text
    .p2align 2
    .globl ats2851_loader_sync_code
    .type ats2851_loader_sync_code, @function
    .ent ats2851_loader_sync_code
ats2851_loader_sync_code:
    /* Keep the last byte inclusive so a range can end at UINT32_MAX. */
    beqz  $a1, .Lempty
    addiu $t0, $a1, -1
    beqz  $a0, .Linvalid
    addu  $t0, $a0, $t0
    sltu  $t1, $t0, $a0
    bnez  $t1, .Linvalid
    nop

    sync
    rdhwr $t1, $1          /* Minimum SYNCI step. Zero needs barriers only. */
    beqz  $t1, .Lpublish
    nop
.Lline:
    synci 0($a0)
    subu  $t2, $t0, $a0
    sltu  $t2, $t2, $t1
    beqz  $t2, .Lline
    addu  $a0, $a0, $t1
    /* An unaligned final byte may lie past the last step's cache line. */
    synci 0($t0)
.Lpublish:
    sync
    jr.hb $ra
    move  $v0, $zero
.Lempty:
    jr    $ra
    move  $v0, $zero
.Linvalid:
    jr    $ra
    addiu $v0, $zero, 1
    .end ats2851_loader_sync_code
    .size ats2851_loader_sync_code, .-ats2851_loader_sync_code

    .globl ats2851_loader_data_cache_line_bytes
    .type ats2851_loader_data_cache_line_bytes, @function
    .ent ats2851_loader_data_cache_line_bytes
ats2851_loader_data_cache_line_bytes:
.Ldata_cache_line_bytes:
    mfc0  $t0, $16, 0       /* Config0.M indicates Config1 is present. */
    bgez  $t0, .Ldata_cache_unknown
    nop
    mfc0  $t0, $16, 1
    ext   $t0, $t0, 10, 3   /* Config1.DL encodes log2(line bytes) - 1. */
    beqz  $t0, .Ldata_cache_return
    move  $v0, $zero
    addiu $t1, $t0, -7
    beqz  $t1, .Ldata_cache_unknown
    addiu $v0, $zero, 2
    sllv  $v0, $v0, $t0
.Ldata_cache_return:
    jr    $ra
    nop
.Ldata_cache_unknown:
    jr    $ra
    addiu $v0, $zero, -1
    .end ats2851_loader_data_cache_line_bytes
    .size ats2851_loader_data_cache_line_bytes, .-ats2851_loader_data_cache_line_bytes

    .globl ats2851_loader_dma_rx_sync
    .type ats2851_loader_dma_rx_sync, @function
    .ent ats2851_loader_dma_rx_sync
ats2851_loader_dma_rx_sync:
    beqz  $a1, .Ldma_empty
    addiu $t0, $a1, -1
    beqz  $a0, .Ldma_invalid
    addu  $t0, $a0, $t0
    sltu  $t1, $t0, $a0
    bnez  $t1, .Ldma_invalid
    move  $t3, $ra

    /* The local leaf uses only v0, t0 and t1. */
    bal   .Ldata_cache_line_bytes
    nop
    move  $ra, $t3
    bltz  $v0, .Ldma_unknown
    addiu $t0, $v0, -1
    beqz  $v0, .Ldma_done
    or    $t1, $a0, $a1
    and   $t1, $t1, $t0
    bnez  $t1, .Ldma_invalid
    nop

    sync
.Ldma_line:
    cache 0x15, 0($a0)     /* Primary data cache Hit Writeback Invalidate. */
    subu  $a1, $a1, $v0
    bnez  $a1, .Ldma_line
    addu  $a0, $a0, $v0
.Ldma_done:
    sync
.Ldma_empty:
    jr    $ra
    move  $v0, $zero
.Ldma_invalid:
    jr    $ra
    addiu $v0, $zero, 1
.Ldma_unknown:
    jr    $ra
    addiu $v0, $zero, 2
    .end ats2851_loader_dma_rx_sync
    .size ats2851_loader_dma_rx_sync, .-ats2851_loader_dma_rx_sync
    .set pop
