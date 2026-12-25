# Linux o32 entry and I/O callbacks for running Rust harnesses in QEMU.
.set noreorder
.text
.globl _start
.type _start, @function
_start:
    .if {stack_bytes}
    la $t0, .Lstack_bottom
    la $sp, .Lstack_top
    li $t1, 0xb5e5c0de
.Lstack_fill:
    sw $t1, 0($t0)
    addiu $t0, $t0, 4
    bne $t0, $sp, .Lstack_fill
    nop
    .endif
    addiu $sp, $sp, -32
    sw $zero, 16($sp)
    la $t0, read_input
    sw $t0, 20($sp)
    la $t0, write_output
    sw $t0, 24($sp)
    la $t9, {entry}
    jalr $t9
    addiu $a0, $sp, 16
    move $a0, $v0
    li $v0, 4001
    syscall
.size _start, .-_start

read_input:
    li $a0, 0
    li $v0, 4003
    b call_io
    nop
write_output:
    li $a0, 1
    li $v0, 4004
call_io:
    syscall
    beqz $a3, return_io
    nop
    subu $v0, $zero, $v0
return_io:
    jr $ra
    nop

.if {stack_bytes}
# Scan upwards for the first word changed by a stack write.
.globl ats2851_stack_watermark
.type ats2851_stack_watermark, @function
ats2851_stack_watermark:
    la $t0, .Lstack_bottom
    la $t1, .Lstack_top
    li $t2, 0xb5e5c0de
.Lstack_scan:
    beq $t0, $t1, .Lstack_found
    nop
    lw $t3, 0($t0)
    bne $t3, $t2, .Lstack_found
    nop
    b .Lstack_scan
    addiu $t0, $t0, 4
.Lstack_found:
    jr $ra
    subu $v0, $t1, $t0
.size ats2851_stack_watermark, .-ats2851_stack_watermark

.section .bss.ats2851_test_stack, "aw", @nobits
.balign 16
.Lstack_bottom:
    .space {stack_bytes}
.Lstack_top:
.endif
