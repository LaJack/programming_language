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

// Values with bits that their Jack types do not have
uint8_t c_flag(uint32_t index) { return index ? 0xFD : 0xFE; }
uint16_t c_sample(void) { return 0xFFFF; }
uint32_t c_address(void) { return 0xFF123456; }
uint8_t c_mode(void) { return 0xFE; }

extern uint32_t jack_received(uint8_t flag, uint16_t sample, uint32_t address, uint8_t mode);

uint32_t c_send(uint32_t (*handler)(uint16_t)) {
    return jack_received(0xFF, 0xD234, 0x99000001, 0xF1) * 10 + handler(0xC001);
}

typedef struct { uint16_t bits; } reading;

reading c_reading(void) { return (reading){0xD234}; }

extern uint32_t jack_reading(reading r);
uint32_t c_send_reading(void) { return jack_reading((reading){0x9234}); }
