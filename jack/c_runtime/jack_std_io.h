#ifndef JACK_STD_IO_H
#define JACK_STD_IO_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

/* C layouts of the Jack values these helpers exchange with LLVM-compiled code. */
typedef struct jack_str {
    const char *data;
    size_t len;
} jack_str;

typedef struct jack_slice_u8 {
    uint8_t *data;
    size_t len;
} jack_slice_u8;

typedef struct jack_in_slice_u8 {
    const uint8_t *data;
    size_t len;
} jack_in_slice_u8;

typedef struct jack_in_slice_str {
    const jack_str *data;
    size_t len;
} jack_in_slice_str;

jack_str jack_string_view(const uint8_t *data, size_t length);
jack_in_slice_u8 jack_bytes_view(const uint8_t *data, size_t length);
jack_slice_u8 jack_bytes_view_mut(uint8_t *data, size_t length);
uint8_t jack_str_byte(jack_str value, size_t index);
int32_t jack_process_init_args(int argc, char **argv);
jack_in_slice_str jack_process_arguments(void);
void jack_process_dispose_args(void);

/* Reports an error that became fatal (D22) and where, then aborts. */
_Noreturn void jack_fatal(const char *type, const char *site);

FILE *jack_std_io_open_read(jack_str path);

FILE *jack_io_open(jack_str path, uint8_t mode);
int32_t jack_io_last_error(void);
int32_t jack_io_read(FILE *file, uint8_t *data, size_t length, size_t *count);
int32_t jack_io_write(FILE *file, const uint8_t *data, size_t length, size_t *count);
int32_t jack_io_write_str(FILE *file, jack_str value, size_t *count);
int32_t jack_io_flush(FILE *file);
int32_t jack_io_close(FILE *file);
void jack_io_close_discard(FILE *file);
int32_t jack_io_seek(FILE *file, int64_t offset, int32_t origin, size_t *position);
int32_t jack_io_tell(FILE *file, size_t *position);
int32_t jack_io_metadata(jack_str path, size_t *size, bool *is_file, bool *is_directory);
int32_t jack_io_canonical_path(jack_str path, uint8_t *data, size_t capacity, size_t *length);
FILE *jack_io_stdin(void);
FILE *jack_io_stdout(void);
FILE *jack_io_stderr(void);

#endif
