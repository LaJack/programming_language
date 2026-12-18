/* PSCI SYSTEM_OFF: QEMU's virt machine answers it, and exits. */
void qemu_power_off(void) {
    register unsigned long function __asm__("x0") = 0x84000008;
    __asm__ volatile("hvc #0" : : "r"(function));
    for (;;) {
    }
}
