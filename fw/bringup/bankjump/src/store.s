@ The page store of `bankjump` (PG-4, 02 §3.7): one common code page, then
@ one page of each of three banks, 8 KiB each. Only position-independent
@ code: it runs at the page's address in the code window, not here.
@
@ Every function folds a number into r0 (`r0 = r0 * 31 + n`), so the result
@ names the functions that ran and their order; `main.rs` has the same sums.

    .syntax unified
    .thumb

    .equ BANK_A, 0x400000
    .equ BANK_B, 0x440000
    .equ BANK_C, 0x480000
    .equ COMMON, 0x200000

    .macro fold n
    movs r2, #31
    muls r0, r2, r0
    adds r0, #\n
    .endm

    .macro at page, off
    .org bank_store + 0x2000 * \page + \off, 0xff
    .endm

    .section .rodata.bank_store, "a"
    .balign 1024
    .global bank_store
bank_store:

@ --- common page, 0x200000 -------------------------------------------------
@ common_c: calls bank C, then bank A.
    at 0, 0x000
    push {r4, lr}
    fold 8
    ldr r3, =BANK_C + 0x800 + 1
    blx r3
    ldr r3, =BANK_A + 0x000 + 1
    blx r3
    fold 9
    pop {r4, pc}
    .ltorg

@ --- bank A, link 0x400000 ------------------------------------------------
@ a_leaf: returns with BX LR.
    at 1, 0x000
a_leaf:
    fold 1
    bx lr

@ a_nest: A -> B -> common -> C, A; then itself through a pointer, and near.
    at 1, 0x100
    push {r4, lr}
    fold 4
    ldr r3, =BANK_B + 0x500 + 1
    blx r3
    fold 5
    ldr r3, =BANK_A + 0x000 + 1
    blx r3
    bl a_leaf
    pop {r4, pc}
    .ltorg

@ a_tail: tail calls A -> B -> C, which returns to A's caller.
    at 1, 0x200
    fold 10
    ldr r3, =BANK_B + 0x600 + 1
    bx r3
    .ltorg

@ a_tail_frame: a call that returns, then a tail call with LR (a gate) from
@ the stack.
    at 1, 0x280
    push {r4, lr}
    fold 13
    ldr r3, =BANK_B + 0x400 + 1
    blx r3
    pop.w {r4, lr}
    ldr r3, =BANK_B + 0x600 + 1
    bx r3
    .ltorg

@ a_it: calls that end IT blocks, and a return that does.
    at 1, 0x300
    push {r4, lr}
    fold 14
    ldr r3, =BANK_B + 0x700 + 1
    cmp r0, r0
    it eq
    blxeq r3
    fold 15
    ldr r3, =BANK_B + 0x700 + 1
    cmp sp, #0
    itttt ne
    addne r0, #1
    addne r0, #1
    addne r0, #1
    blxne r3
    cmp r0, r0
    it eq
    popeq {r4, pc}
    udf #1
    .ltorg

@ a_loop(n, f): calls f n times (timing; f gets and gives r0).
    at 1, 0x400
    push {r4, r5, r6, lr}
    mov r4, r0
    mov r5, r1
    movs r0, #0
1:  blx r5
    subs r4, #1
    bne 1b
    pop {r4, r5, r6, pc}

@ a_pend(x, reg, bit): pends an interrupt line inside the bank.
    at 1, 0x500
    push {r4, lr}
    str r2, [r1]
    dsb
    isb
    fold 17
    pop {r4, pc}

@ a_apart: as b_apart, in bank A.
    at 1, 0xc00
    fold 1
    bx lr

@ --- bank B, link 0x440000 ------------------------------------------------
@ b_pop: returns with POP {.., pc}.
    at 2, 0x400
    push {r4, lr}
    fold 2
    pop {r4, pc}

@ b_nest
    at 2, 0x500
    push {r4, lr}
    fold 6
    ldr r3, =COMMON + 0x000 + 1
    blx r3
    fold 7
    pop {r4, pc}
    .ltorg

@ b_tail
    at 2, 0x600
    fold 11
    ldr r3, =BANK_C + 0x900 + 1
    bx r3
    .ltorg

@ b_it: returns from the end of an IT block. Its first instructions set
@ flags and must all run (no IT state left over from the call).
    at 2, 0x700
    fold 16
    cmp r0, r0
    it eq
    bxeq lr
    udf #2

@ b_fp(s0, s1, s2) = (s0 + s1) * s2
    at 2, 0x780
    vadd.f32 s0, s0, s1
    vmul.f32 s0, s0, s2
    bx lr

@ b_pend
    at 2, 0x7c0
    push {r4, lr}
    str r2, [r1]
    dsb
    isb
    fold 18
    pop {r4, pc}

@ b_apart: as a_leaf, on a physical line that neither a_loop nor any code
@ it runs with uses (a_loop is on line 1, b_pop too).
    at 2, 0xc00
    fold 1
    bx lr

@ --- bank C, link 0x480000 ------------------------------------------------
@ c_popw: returns with POP.W.
    at 3, 0x800
    push.w {r4, r5, r6, r7, r8, lr}
    fold 3
    pop.w {r4, r5, r6, r7, r8, pc}

@ c_tail: the end of the tail calls.
    at 3, 0x900
    fold 12
    bx lr

@ c_pend
    at 3, 0xa00
    push {r4, lr}
    str r2, [r1]
    dsb
    isb
    fold 19
    pop {r4, pc}

    .org bank_store + 0x8000, 0xff

@ --- resident --------------------------------------------------------------
@ BL and B.W straight to a link address, as pagelink's calls into banks are.
    .section .text.bank_bl, "ax"
    .global ram_bl
    .type ram_bl, %function
    .thumb_func
ram_bl:
    push {r4, lr}
    bl BANK_A_LEAF
    pop {r4, pc}

    .global ram_leaf
    .type ram_leaf, %function
    .thumb_func
ram_leaf:
    fold 1
    bx lr
