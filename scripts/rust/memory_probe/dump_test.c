/* 僅測探針：在標頭寫出後停住 dump，檢查最終檔名不會提早出現。 */
#define _GNU_SOURCE
#include <stdarg.h>
#include <stdio.h>
#include <unistd.h>
static int paused;
static int paused_fprintf(FILE *out, const char *fmt, ...) {
    va_list args; va_start(args, fmt);
    int rc = vfprintf(out, fmt, args); va_end(args);
    if (!paused) {
        paused = 1; fflush(out); puts("paused"); fflush(stdout);
        char c; if (read(STDIN_FILENO, &c, 1) != 1) _exit(2);
    }
    return rc;
}
#define fprintf paused_fprintf
/* 關閉 constructor 與配置攔截；本案例只啟動 dump worker。 */
#define malloc probe_malloc
#define calloc probe_calloc
#define free probe_free
#define realloc probe_realloc
#include "probe_under_test.c"
int main(void) {
    inside = 1;
    entries = mmap(NULL, sizeof(struct entry)*N, PROT_READ|PROT_WRITE,
                   MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    pipe(channel); pthread_t t; pthread_create(&t, NULL, dump, NULL);
    notify(SIGUSR2);
    /* dump 關閉及改名後由 Python 結束此測試行程。 */
    pthread_join(t, NULL);
    return 0;
}
