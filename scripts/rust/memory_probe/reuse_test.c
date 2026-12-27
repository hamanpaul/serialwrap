/* 僅測探針：假配置器以固定順序重用舊位址，不啟動 daemon。 */
#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <stdatomic.h>
#include <sched.h>
#include <stdlib.h>
#include <pthread.h>
#include <stdio.h>
#include <sys/resource.h>
static atomic_int stage;
static _Thread_local int worker;
static pthread_mutex_t lock;
static int test_lock(pthread_mutex_t *p) {
    if (worker && p == &lock) atomic_store(&stage, 2);
    return pthread_mutex_lock(p);
}
static int test_unlock(pthread_mutex_t *p) {
    int rc = pthread_mutex_unlock(p);
    if (worker && p == &lock) atomic_store(&stage, 3);
    return rc;
}
static char old_block[64], moved_block[64];
static void *fake_malloc(size_t n) { (void)n; return old_block; }
static void *fake_calloc(size_t n, size_t s) { (void)n; (void)s; return old_block; }
static void fake_free(void *p) { (void)p; }
static void *fake_realloc(void *p, size_t n) {
    (void)p;
    if (n == 999) { errno = ENOMEM; return NULL; }
    if (!n) return NULL;
    if (n == 33) return old_block;
    /* 舊版沒有持鎖：讓 B 完成登記才返回；新版持鎖：B 到達鎖即可返回。 */
    int rc = pthread_mutex_trylock(&lock);
    int required = rc == 0 ? 3 : 2;
    if (rc == 0) pthread_mutex_unlock(&lock);
    atomic_store(&stage, 1);
    while (atomic_load(&stage) < required) sched_yield();
    return moved_block;
}
#define __libc_malloc fake_malloc
#define __libc_calloc fake_calloc
#define __libc_realloc fake_realloc
#define __libc_free fake_free
#define malloc probe_malloc
#define calloc probe_calloc
#define realloc probe_realloc
#define free probe_free
#define pthread_mutex_lock test_lock
#define pthread_mutex_unlock test_unlock
#include "probe_under_test.c"
#undef pthread_mutex_lock
#undef pthread_mutex_unlock
#undef malloc
#undef calloc
#undef realloc
#undef free
static size_t tracked(void *p) {
    for (size_t i=0; i<N; i++) if(entries[i].ptr==p) return entries[i].size;
    return 0;
}
static void *reuse(void *arg) {
    (void)arg;
    while (atomic_load(&stage) < 1) sched_yield();
    worker=1;
    assert(probe_malloc(22)==old_block);
    return NULL;
}
int main(void) {
    struct rlimit limit={0,0}; setrlimit(RLIMIT_CORE,&limit);
    entries=calloc(N,sizeof(*entries)); assert(entries);
    assert(probe_malloc(11)==old_block);
    pthread_t b; assert(pthread_create(&b,NULL,reuse,NULL)==0);
    assert(probe_realloc(old_block,44)==moved_block);
    assert(pthread_join(b,NULL)==0);
    size_t old=tracked(old_block), moved=tracked(moved_block);
    printf("重用位址存活 bytes=%zu，搬移配置 bytes=%zu，missed=%zu\n",old,moved,missed);
    fflush(stdout);
    if (old!=22 || moved!=44 || missed!=0) return 1;
    assert(probe_realloc(old_block,999)==NULL);
    assert(tracked(old_block)==22); /* 失敗不得刪掉舊紀錄。 */
    assert(probe_realloc(old_block,33)==old_block);
    assert(tracked(old_block)==33);
    assert(probe_realloc(old_block,0)==NULL);
    assert(tracked(old_block)==0 && tracked(moved_block)==44);
    probe_free(moved_block); assert(tracked(moved_block)==0);
    puts("位址重用、失敗、原址與零長度 realloc 全部通過");
    return 0;
}
