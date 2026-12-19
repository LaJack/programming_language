/* qemu_virt.c: what the chip support library needs from C: a hypervisor
 * call, and what tests do that Jack does not allow. Added to every program of tests/qemu. */

/* PSCI SYSTEM_OFF: QEMU's virt machine answers it, and exits. */
void qemu_power_off(void) {
    register unsigned long function __asm__("x0") = 0x84000008;
    __asm__ volatile("hvc #0" : : "r"(function));
    for (;;) {
    }
}

/* Writes every byte of a buffer, so that it must exist. */
void fill(unsigned char *buffer, unsigned long length) {
    for (unsigned long i = 0; i < length; i++) {
        ((volatile unsigned char *)buffer)[i] = (unsigned char)i;
    }
}

/* Measures the stack: paints what is free, then finds how deep it went. */
extern unsigned long __stack_floor[], __stack_top[];

void stack_paint(void) {
    unsigned long sp;
    __asm__ volatile("mov %0, sp" : "=r"(sp));
    for (volatile unsigned long *p = __stack_floor; (unsigned long)p < sp - 64; p++) *p = 0x5AA55AA55AA55AA5;
}

unsigned int stack_used(void) {
    const volatile unsigned long *p = __stack_floor;
    while (*p == 0x5AA55AA55AA55AA5) p++;
    return (unsigned int)((unsigned long)__stack_top - (unsigned long)p);
}

/* How the MMU maps an address, for a read or a write: 0 when it refuses,
 * otherwise 1 for device memory and 2 for normal, cached memory. */
unsigned int mapping(unsigned long address, unsigned int write) {
    unsigned long result;
    if (write) {
        __asm__ volatile("at s1e1w, %0" : : "r"(address));
    } else {
        __asm__ volatile("at s1e1r, %0" : : "r"(address));
    }
    __asm__ volatile("isb\n\tmrs %0, par_el1" : "=r"(result));
    if (result & 1) return 0;
    return result >> 56 == 0xff ? 2 : result >> 56 == 0 ? 1 : 3;
}

/* The address of some code. */
unsigned long code_address(void) {
    return (unsigned long)mapping;
}

/* Runs what is at an address. */
void execute(unsigned long address) {
    ((void (*)(void))address)();
}

/* Writes a byte at an address. */
void poke(unsigned long address) {
    *(volatile unsigned char *)address = 1;
}
