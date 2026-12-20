/* The Cortex-A72's startup, the part that cannot be Jack: reaching EL1 with a
 * stack, and saving the registers when an exception happens. It calls the
 * functions std/startup_a72.jack exports. */

/* Firmware such as U-Boot enters the program at EL2 with its MMU and caches
 * on. What they hold of the program is written back to memory, with no access
 * to memory until they are off; then EL1 gets what belongs to it: the timers,
 * the GIC's system registers, the FP/SIMD unit. EL3 is the firmware's: the
 * program does not start there. The hypervisor call of the level above, if it
 * has one, stays available. */
#define JACK_CACHES_OFF(level)                                                                        \
    "    mrs x0, sctlr_" level "\n"                                                                   \
    "    mov x1, #0x1005\n"                                                                           \
    "    bic x0, x0, x1\n"                                                                            \
    "    msr sctlr_" level ", x0\n"                                                                   \
    "    isb\n"

__asm__(
    ".section .text.start, \"ax\"\n"
    ".global _start\n"
    "_start:\n"
    "    msr daifset, #15\n"
    /* Core 0 runs, the others wait. */
    "    mrs x0, mpidr_el1\n"
    "    and x0, x0, #0xffffff\n"
    "    cbnz x0, 9f\n"
    /* Write back and drop each range of the program's memory. */
    "    mrs x4, ctr_el0\n"
    "    ubfx x4, x4, #16, #4\n"
    "    mov x5, #4\n"
    "    lsl x4, x5, x4\n"
    "    sub x5, x4, #1\n"
    "    ldr x0, =__cleaned_start\n"
    "    ldr x1, =__cleaned_end\n"
    "1:  cmp x0, x1\n"
    "    b.hs 3f\n"
    "    ldp x2, x3, [x0], #16\n"
    "    bic x2, x2, x5\n"
    "2:  cmp x2, x3\n"
    "    b.hs 1b\n"
    "    dc civac, x2\n"
    "    add x2, x2, x4\n"
    "    b 2b\n"
    "3:  dsb sy\n"
    "    mrs x0, currentel\n"
    "    cmp x0, #(1 << 2)\n"
    "    b.eq 4f\n"
    "    cmp x0, #(2 << 2)\n"
    "    b.ne 9f\n"
    JACK_CACHES_OFF("el2")
    "    tlbi alle2\n"
    "    mov x0, #(1 << 31)\n" /* EL1 is AArch64, and gets its interrupts */
    "    msr hcr_el2, x0\n"
    "    mrs x0, cnthctl_el2\n"
    "    orr x0, x0, #3\n"
    "    msr cnthctl_el2, x0\n"
    "    msr cntvoff_el2, xzr\n"
    "    mov x0, #0x33ff\n"
    "    msr cptr_el2, x0\n"
    "    msr hstr_el2, xzr\n"
    "    msr vttbr_el2, xzr\n"
    "    mrs x0, mdcr_el2\n"
    "    and x0, x0, #0x1f\n"
    "    msr mdcr_el2, x0\n"
    "    mrs x0, midr_el1\n"
    "    msr vpidr_el2, x0\n"
    "    mrs x0, mpidr_el1\n"
    "    msr vmpidr_el2, x0\n"
    "    mrs x0, s3_4_c12_c9_5\n" /* ICC_SRE_EL2 */
    "    mov x1, #9\n"
    "    orr x0, x0, x1\n"
    "    msr s3_4_c12_c9_5, x0\n"
    "    isb\n"
    "    msr s3_4_c12_c11_0, xzr\n" /* ICH_HCR_EL2 */
    "    ldr x0, =0x30d00800\n"
    "    msr sctlr_el1, x0\n"
    "    mov x0, #0x3c5\n" /* EL1 with its own stack pointer, all masked */
    "    msr spsr_el2, x0\n"
    "    adr x0, 4f\n"
    "    msr elr_el2, x0\n"
    "    eret\n"
    "4:\n" JACK_CACHES_OFF("el1")
    "    tlbi vmalle1\n"
    "    ic iallu\n"
    "    dsb sy\n"
    "    isb\n"
    "    msr cntp_ctl_el0, xzr\n" /* its timers may be running */
    "    msr cntv_ctl_el0, xzr\n"
    /* The GIC's system registers, for critical; nothing is signaled yet. */
    "    mrs x0, icc_sre_el1\n"
    "    orr x0, x0, #1\n"
    "    msr icc_sre_el1, x0\n"
    "    isb\n"
    "    msr icc_igrpen1_el1, xzr\n"
    "    mov x0, #0xff\n"
    "    msr icc_pmr_el1, x0\n"
    "    msr spsel, #1\n"
    "    ldr x0, =__stack_top\n"
    "    mov sp, x0\n"
    "    mov x0, #(3 << 20)\n"
    "    msr cpacr_el1, x0\n"
    "    ldr x0, =jack_exception_vectors\n"
    "    msr vbar_el1, x0\n"
    "    isb\n"
    "    bl jack_before_memory\n"
    "    bl jack_initialize_memory\n"
    "    mov x0, sp\n"
    "    bl jack_turn_on_mmu\n"
    "    bl jack_start_interrupts\n"
    "    msr daifclr, #6\n" /* errors and interrupts; fast ones are not used */
    "    bl jack_start\n"
    "9:  wfe\n"
    "    b 9b\n"
    "    .ltorg\n"
    ".text\n");

/* The exception vector table: interrupts go to the dispatch, anything else is
 * unexpected. An entry saves the registers a C function may change, and the
 * return state, so that a higher priority can preempt it. */
#define JACK_SAVE \
    "    sub sp, sp, #768\n" \
    "    stp x0, x1, [sp, #0]\n    stp x2, x3, [sp, #16]\n    stp x4, x5, [sp, #32]\n" \
    "    stp x6, x7, [sp, #48]\n    stp x8, x9, [sp, #64]\n    stp x10, x11, [sp, #80]\n" \
    "    stp x12, x13, [sp, #96]\n    stp x14, x15, [sp, #112]\n    stp x16, x17, [sp, #128]\n" \
    "    stp x18, x29, [sp, #144]\n    str x30, [sp, #160]\n" \
    "    mrs x0, elr_el1\n    mrs x1, spsr_el1\n    stp x0, x1, [sp, #176]\n" \
    "    mrs x0, fpsr\n    mrs x1, fpcr\n    stp x0, x1, [sp, #192]\n" \
    "    stp q0, q1, [sp, #256]\n    stp q2, q3, [sp, #288]\n    stp q4, q5, [sp, #320]\n" \
    "    stp q6, q7, [sp, #352]\n    stp q8, q9, [sp, #384]\n    stp q10, q11, [sp, #416]\n" \
    "    stp q12, q13, [sp, #448]\n    stp q14, q15, [sp, #480]\n    stp q16, q17, [sp, #512]\n" \
    "    stp q18, q19, [sp, #544]\n    stp q20, q21, [sp, #576]\n    stp q22, q23, [sp, #608]\n" \
    "    stp q24, q25, [sp, #640]\n    stp q26, q27, [sp, #672]\n    stp q28, q29, [sp, #704]\n" \
    "    stp q30, q31, [sp, #736]\n"
#define JACK_RESTORE \
    "    ldp q0, q1, [sp, #256]\n    ldp q2, q3, [sp, #288]\n    ldp q4, q5, [sp, #320]\n" \
    "    ldp q6, q7, [sp, #352]\n    ldp q8, q9, [sp, #384]\n    ldp q10, q11, [sp, #416]\n" \
    "    ldp q12, q13, [sp, #448]\n    ldp q14, q15, [sp, #480]\n    ldp q16, q17, [sp, #512]\n" \
    "    ldp q18, q19, [sp, #544]\n    ldp q20, q21, [sp, #576]\n    ldp q22, q23, [sp, #608]\n" \
    "    ldp q24, q25, [sp, #640]\n    ldp q26, q27, [sp, #672]\n    ldp q28, q29, [sp, #704]\n" \
    "    ldp q30, q31, [sp, #736]\n" \
    "    ldp x0, x1, [sp, #192]\n    msr fpsr, x0\n    msr fpcr, x1\n" \
    "    ldp x0, x1, [sp, #176]\n    msr elr_el1, x0\n    msr spsr_el1, x1\n" \
    "    ldp x0, x1, [sp, #0]\n    ldp x2, x3, [sp, #16]\n    ldp x4, x5, [sp, #32]\n" \
    "    ldp x6, x7, [sp, #48]\n    ldp x8, x9, [sp, #64]\n    ldp x10, x11, [sp, #80]\n" \
    "    ldp x12, x13, [sp, #96]\n    ldp x14, x15, [sp, #112]\n    ldp x16, x17, [sp, #128]\n" \
    "    ldp x18, x29, [sp, #144]\n    ldr x30, [sp, #160]\n" \
    "    add sp, sp, #768\n    eret\n"
#define JACK_UNEXPECTED "    .balign 128\n    b jack_unexpected\n"

__asm__(
    ".section .text.vectors, \"ax\"\n"
    ".balign 2048\n"
    "jack_exception_vectors:\n"
    JACK_UNEXPECTED JACK_UNEXPECTED JACK_UNEXPECTED JACK_UNEXPECTED
    JACK_UNEXPECTED
    "    .balign 128\n    b 1f\n"
    JACK_UNEXPECTED
    JACK_UNEXPECTED
    JACK_UNEXPECTED JACK_UNEXPECTED JACK_UNEXPECTED JACK_UNEXPECTED
    JACK_UNEXPECTED JACK_UNEXPECTED JACK_UNEXPECTED JACK_UNEXPECTED
    "1:\n" JACK_SAVE "    bl jack_interrupt\n" JACK_RESTORE
    ".text\n");

/* What clang calls for copies and zeros too long to write in place. */
typedef uint64_t __attribute__((may_alias)) jack_word;

void *memcpy(void *destination, const void *source, size_t n) {
    uint8_t *d = destination;
    const uint8_t *s = source;
    if ((((uintptr_t)d | (uintptr_t)s) & 7) == 0) {
        for (; n >= 8; n -= 8, d += 8, s += 8) *(jack_word *)d = *(const jack_word *)s;
    }
    while (n--) *d++ = *s++;
    return destination;
}

void *memset(void *destination, int value, size_t n) {
    uint8_t *d = destination;
    if (((uintptr_t)d & 7) == 0) {
        uint64_t word = (uint8_t)value * 0x0101010101010101ull;
        for (; n >= 8; n -= 8, d += 8) *(jack_word *)d = word;
    }
    while (n--) *d++ = (uint8_t)value;
    return destination;
}
