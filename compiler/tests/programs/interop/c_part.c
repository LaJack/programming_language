#include <stdint.h>

uint32_t c_counter = 40;
const uint16_t c_limits[3] = {10, 20, 30};

void c_notify(void (*handler)(uint32_t), uint32_t times) {
    for (uint32_t i = 1; i <= times; i++) handler(i);
}

extern uint32_t jack_double(uint32_t);

uint32_t c_apply(uint32_t x) {
    return jack_double(x) + 1;
}

const char *c_name(uint32_t index) {
    static const char *const names[] = {"uart0", ""};
    return index < 2 ? names[index] : 0;
}
