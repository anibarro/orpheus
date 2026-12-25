# Linux o32 harness for running the Rust codegen sample under QEMU user mode.
.set noreorder
.text
.globl _start
.type _start, @function
_start:
    addiu $sp, $sp, -16
    la $s0, vectors
    la $s1, vectors_end
check_vector:
    move $a0, $s0
    lw $a1, 16($s0)
    la $t9, ats2851_toolchain_check
.ifdef COMPRESSED
    # Bit zero selects MIPS16 at the target of the indirect call.
    ori $t9, $t9, 1
.endif
    jalr $t9
    nop
    lw $t0, 20($s0)
    bne $v0, $t0, failure
    addiu $s0, $s0, 24
    bne $s0, $s1, check_vector
    nop
    move $a0, $zero
    b exit
    nop
failure:
    li $a0, 1
exit:
    li $v0, 4001
    syscall
.size _start, .-_start

.section .rodata
.p2align 2
vectors:
    # Four input words, accumulator seed, expected result.
    .word 0x01234567, 0x89abcdef, 0xdeadbeef, 0xffff0000, 0x12345678, 0x5906d2df
    .word 0xffffffff, 0x01000000, 0, 0, 0, 0
    .word 0, 0, 0, 0, 0x89abcdef, 0x89abcdef
vectors_end:
