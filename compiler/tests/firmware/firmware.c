/* A stand-in for the firmware of a board such as the LX2160A, for QEMU's virt
 * machine with EL3 and EL2. Like TF-A, it runs at EL3 and leaves every
 * interrupt to the other side, as group 1, keeping group 0 to itself; like
 * U-Boot, it enters the program at EL2 with the MMU and the caches on, and
 * does not tidy up: a timer interrupt is enabled and pending, and memory holds
 * garbage, between the two addresses the test gives at 0x45FF0000. */

__asm__(
    ".section .text.start, \"ax\"\n"
    ".global _start\n"
    "_start:\n"
    "    adr x0, vectors\n"
    "    msr vbar_el3, x0\n"
    "    msr vbar_el2, x0\n"
    "    ldr x0, =stack + 4096\n"
    "    mov sp, x0\n"
    "    msr cptr_el3, xzr\n"
    "    mov x0, #0xf\n"
    "    msr s3_6_c12_c12_5, x0\n" /* ICC_SRE_EL3 */
    "    isb\n"
    /* Otherwise the other side could not change it. */
    "    mov x0, #0xff\n"
    "    msr icc_pmr_el1, x0\n"
    "    bl secure_setup\n"
    "    mov x0, #0x535\n" /* non-secure, fast interrupts to EL3, hypervisor calls, AArch64 */
    "    msr scr_el3, x0\n"
    "    mov x0, #0x3c9\n" /* EL2 with its own stack pointer, all masked */
    "    msr spsr_el3, x0\n"
    "    adr x0, 1f\n"
    "    msr elr_el3, x0\n"
    "    eret\n"
    "1:  ldr x0, =stack + 4096\n"
    "    mov sp, x0\n"
    "    bl normal_setup\n"
    "    ldr x0, =0x40100000\n"
    "    br x0\n"
    "    .ltorg\n"
    /* From a lower level: the power off call goes from EL2 to EL3, which
     * stops QEMU through semihosting. Anything else does not return. */
    "    .balign 2048\n"
    "vectors:\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n    b 9f\n"
    "    .balign 128\n"
    "    mrs x1, currentel\n"
    "    cmp x1, #(3 << 2)\n"
    "    b.eq 2f\n"
    "    smc #0\n"
    "    b 9f\n"
    "2:  mrs x1, esr_el3\n"
    "    lsr x1, x1, #26\n"
    "    cmp x1, #0x17\n" /* a call, and not an access EL3 refuses */
    "    b.ne 9f\n"
    "    adr x1, 3f\n"
    "    mov x0, #0x18\n"
    "    hlt #0xf000\n"
    "    .balign 8\n"
    "3:  .quad 0x20026, 0\n"
    "    .balign 128\n"
    "9:  wfe\n"
    "    b 9b\n"
    "    .balign 2048\n"
    ".text\n");

unsigned char stack[4096] __attribute__((aligned(16)));
static unsigned long table[512] __attribute__((aligned(4096)));

static void write32(unsigned long address, unsigned value) {
    *(volatile unsigned *)address = value;
}

#define GICD 0x08000000ul
#define GICR 0x080A0000ul

void secure_setup(void) {
    write32(GICD, 0x37); /* both securities, affinity routing, every group */
    for (unsigned i = 1; i < 9; i++) write32(GICD + 0x80 + 4 * i, ~0u);
    write32(GICR + 0x14, 0);
    while (*(volatile unsigned *)(GICR + 0x14) & 4) {
    }
    write32(GICR + 0x10080, ~0u);
}

void normal_setup(void) {
    /* Devices, then memory, 1 GiB each. */
    table[0] = 0x0ul | 1 << 10 | 1;
    table[1] = 0x40000000ul | 1 << 10 | 3 << 8 | 1 << 2 | 1;
    __asm__ volatile("msr mair_el2, %0" : : "r"(0xff00ul));
    __asm__ volatile("msr tcr_el2, %0" : : "r"(0x80823519ul));
    __asm__ volatile("msr ttbr0_el2, %0" : : "r"(table));
    __asm__ volatile("dsb sy\n\ttlbi alle2\n\tdsb sy\n\tisb\n\tmsr sctlr_el2, %0\n\tisb" : : "r"(0x30c51835ul));
    unsigned long *range = (unsigned long *)0x45ff0000;
    for (volatile unsigned char *p = (unsigned char *)range[0]; p < (unsigned char *)range[1]; p++) *p = 0xa5;
    /* The physical timer, whose time has come. */
    write32(GICR + 0x10100, 1u << 30);
    __asm__ volatile("msr cntp_tval_el0, xzr\n\tmsr cntp_ctl_el0, %0\n\tisb" : : "r"(1ul));
}
