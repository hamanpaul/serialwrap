/* 僅量測用：不連入產品；獨立 mmap 記錄存活配置與呼叫點。 */
#define _GNU_SOURCE
#include <execinfo.h>
#include <fcntl.h>
#include <malloc.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <unistd.h>
#include <string.h>
extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t,size_t);
extern void *__libc_realloc(void*,size_t);
extern void __libc_free(void*);
#define N (1<<18)
struct entry { void *ptr; size_t size; int depth; void *frames[16]; };
static struct entry *entries;
static pthread_mutex_t lock=PTHREAD_MUTEX_INITIALIZER;
static __thread int inside;
static int channel[2];
static size_t missed;
/* 呼叫者已持鎖並設 inside，配置與登記不可被另一條執行緒拆開。 */
static void record_locked(void *p,size_t size,int remove) {
 if(!p) return;
 void *frames[16]; int n=remove?0:backtrace(frames,16);
 size_t h=((uintptr_t)p>>4)%N;
 for(size_t j=0;j<N;j++) {
  struct entry *e=&entries[(h+j)%N];
  if(e->ptr==p) { e->ptr=(void*)1; if(remove) break; }
  if(!remove && (e->ptr==0 || e->ptr==(void*)1)) {
   e->ptr=p; e->size=size; e->depth=n; memcpy(e->frames,frames,n*sizeof(void*)); break;
  }
  if(remove && e->ptr==0) break;
  if(j==N-1) missed++;
 }
}
void *malloc(size_t s) {
 if(inside || !entries) return __libc_malloc(s);
 inside=1; pthread_mutex_lock(&lock);
 void *p=__libc_malloc(s); record_locked(p,s,0);
 pthread_mutex_unlock(&lock); inside=0; return p;
}
void *calloc(size_t n,size_t s) {
 if(inside || !entries) return __libc_calloc(n,s);
 inside=1; pthread_mutex_lock(&lock);
 void *p=__libc_calloc(n,s); record_locked(p,n*s,0);
 pthread_mutex_unlock(&lock); inside=0; return p;
}
void free(void *p) {
 if(inside || !entries) { __libc_free(p); return; }
 inside=1; pthread_mutex_lock(&lock);
 record_locked(p,0,1); __libc_free(p);
 pthread_mutex_unlock(&lock); inside=0;
}
void *realloc(void *p,size_t s) {
 if(inside || !entries) return __libc_realloc(p,s);
 inside=1; pthread_mutex_lock(&lock);
 void *q=__libc_realloc(p,s);
 /* 失敗時原配置仍存活；零長度依本探針限定的 glibc 語意移除。 */
 if(q || !s) { record_locked(p,0,1); record_locked(q,s,0); }
 pthread_mutex_unlock(&lock); inside=0; return q;
}
static void notify(int sig) { (void)sig; char c=1; write(channel[1],&c,1); }
static void *dump(void *arg) {
 (void)arg; inside=1; char c;
 while(read(channel[0],&c,1)==1) {
  const char *path=getenv("SW_HEAP_DUMP");
  if(!path) continue;
  /* 每次請求用自己的暫存檔，只有完整關檔成功才發布成品。 */
  size_t len=strlen(path)+16;
  char *temp=__libc_malloc(len); if(!temp) continue;
  snprintf(temp,len,"%s.tmp.XXXXXX",path);
  int fd=mkstemp(temp);
  if(fd<0) { __libc_free(temp); continue; }
  FILE *out=fdopen(fd,"w");
  if(!out) { close(fd); unlink(temp); __libc_free(temp); continue; }
  pthread_mutex_lock(&lock);
  struct mallinfo2 m=mallinfo2();
  fprintf(out,"mallinfo arena=%zu used=%zu free=%zu mmap=%zu metadata=%zu missed=%zu\n",m.arena,m.uordblks,m.fordblks,m.hblkhd,sizeof(struct entry)*N,missed);
  for(size_t i=0;i<N;i++) if((uintptr_t)entries[i].ptr>1) {
   fprintf(out,"%zu",entries[i].size);
   for(int k=0;k<entries[i].depth;k++) fprintf(out," %p",entries[i].frames[k]);
   fputc('\n',out);
  }
  pthread_mutex_unlock(&lock);
  int failed=ferror(out);
  if(fclose(out)!=0) failed=1;
  if(!failed && rename(temp,path)!=0) failed=1;
  if(failed) unlink(temp);
  __libc_free(temp);
 }
 return NULL;
}
__attribute__((constructor)) static void init(void) {
 inside=1;
 entries=mmap(NULL,sizeof(struct entry)*N,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
 pipe(channel); pthread_t t; pthread_create(&t,NULL,dump,NULL);
 struct sigaction a={0}; a.sa_handler=notify; sigaction(SIGUSR2,&a,NULL);
 inside=0;
}
