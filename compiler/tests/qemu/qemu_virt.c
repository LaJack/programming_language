/* qemu_virt.c: what the chip support library needs from C, for the system
 * registers Jack does not reach yet. Added to every program of tests/qemu. */

/* PSCI SYSTEM_OFF: QEMU's virt machine answers it, and exits. */
void qemu_power_off(void) {
    register unsigned long function __asm__("x0") = 0x84000008;
    __asm__ volatile("hvc #0" : : "r"(function));
    for (;;) {
    }
}

/* The generic timers: an interrupt after `ticks` of the 62.5 MHz counter. */
void virtual_timer_start(unsigned int ticks) {
    __asm__ volatile("msr cntv_tval_el0, %0\n\tmsr cntv_ctl_el0, %1\n\tisb" : : "r"((unsigned long)ticks), "r"(1ul));
}

void virtual_timer_stop(void) {
    __asm__ volatile("msr cntv_ctl_el0, xzr\n\tisb");
}

void physical_timer_start(unsigned int ticks) {
    __asm__ volatile("msr cntp_tval_el0, %0\n\tmsr cntp_ctl_el0, %1\n\tisb" : : "r"((unsigned long)ticks), "r"(1ul));
}

void physical_timer_stop(void) {
    __asm__ volatile("msr cntp_ctl_el0, xzr\n\tisb");
}
