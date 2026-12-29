// common-c reports diagnostics through a printf-style callback without a
// context pointer. Stable Rust cannot define a variadic function, so format
// each message here and hand Rust the finished text with its stream slot.
#include <stdarg.h>
#include <stddef.h>
#include <stdio.h>

#define MAX_MESSAGE 512
#define SLOTS 4

typedef void (*LogSink)(int slot, const char *text, size_t length);
typedef void (*LogMessage)(const char *format, ...);

static LogSink sinks[SLOTS];

static void forward(int slot, const char *format, va_list arguments) {
    char text[MAX_MESSAGE];
    // Returns the untruncated length, or a negative value for a bad format.
    int length = vsnprintf(text, sizeof(text), format, arguments);
    if (length < 0) {
        return;
    }
    if ((size_t)length >= sizeof(text)) {
        length = (int)sizeof(text) - 1;
    }
    sinks[slot](slot, text, (size_t)length);
}

#define DEFINE_CALLBACK(slot)                          \
    static void message_##slot(const char *format, ...) { \
        va_list arguments;                             \
        va_start(arguments, format);                   \
        forward(slot, format, arguments);              \
        va_end(arguments);                             \
    }

DEFINE_CALLBACK(0)
DEFINE_CALLBACK(1)
DEFINE_CALLBACK(2)
DEFINE_CALLBACK(3)

static const LogMessage callbacks[SLOTS] = {message_0, message_1, message_2, message_3};

// Call before the slot's connection starts. Its workers are created later,
// so they always see the sink. Returns NULL for an unknown slot.
LogMessage marslight_log_callback(int slot, LogSink sink) {
    if (slot < 0 || slot >= SLOTS || sink == NULL) {
        return NULL;
    }
    sinks[slot] = sink;
    return callbacks[slot];
}
