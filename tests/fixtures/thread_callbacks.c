#include <stdint.h>
#include <stddef.h>
#ifdef _WIN32
#include <windows.h>
#define API __declspec(dllexport)
typedef HANDLE thread_t;
#define THREAD_RETURN DWORD WINAPI
#define THREAD_END return 0
#else
#include <pthread.h>
#define API __attribute__((visibility("default")))
typedef pthread_t thread_t;
#define THREAD_RETURN void *
#define THREAD_END return NULL
#endif

typedef int32_t (*int_callback)(int32_t);
typedef void (*notify_callback)(int32_t);
typedef double (*double_callback)(double);
typedef float (*float_callback)(float);
typedef void (*bytes_callback)(const unsigned char *, size_t);
struct int_job { int_callback cb; int32_t value; int32_t result; };
static THREAD_RETURN run_int(void *data) {
    struct int_job *job = (struct int_job *)data;
    job->result = job->cb(job->value);
    THREAD_END;
}
static thread_t launch(
#ifdef _WIN32
    LPTHREAD_START_ROUTINE function,
#else
    void *(*function)(void *),
#endif
    void *arg) {
#ifdef _WIN32
    return CreateThread(NULL, 0, function, arg, 0, NULL);
#else
    thread_t thread; pthread_create(&thread, NULL, function, arg); return thread;
#endif
}
static void join(thread_t thread) {
#ifdef _WIN32
    WaitForSingleObject(thread, INFINITE); CloseHandle(thread);
#else
    pthread_join(thread, NULL);
#endif
}

API int32_t call_inline(int_callback cb, int32_t value) { return cb(value); }
API int32_t call_thread(int_callback cb, int32_t value) {
    struct int_job job = {cb, value, 0}; thread_t thread = launch(run_int, &job); join(thread); return job.result;
}
API int32_t call_many(int_callback cb, int32_t value) {
    struct int_job jobs[8]; thread_t threads[8]; int32_t total = 0;
    for (int i=0;i<8;i++) { jobs[i].cb=cb; jobs[i].value=value; jobs[i].result=0; threads[i]=launch(run_int,&jobs[i]); }
    for (int i=0;i<8;i++) { join(threads[i]); total+=jobs[i].result; }
    return total;
}
API double call_double(double_callback cb, double value) { return cb(value); }
API float call_float(float_callback cb, float value) { return cb(value); }

struct bytes_job { bytes_callback cb; };
static THREAD_RETURN run_bytes(void *data) {
    struct bytes_job *job = (struct bytes_job *)data;
    unsigned char bytes[3] = {'a','b','c'}; job->cb(bytes, 3);
    bytes[0]='z'; bytes[1]='z'; bytes[2]='z';
    THREAD_END;
}
API void call_bytes(bytes_callback cb) { struct bytes_job job = {cb}; thread_t thread = launch(run_bytes,&job); join(thread); }

static notify_callback later_callback;
static thread_t later_thread;
#ifdef _WIN32
static HANDLE later_gate;
#else
static pthread_mutex_t later_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t later_cond = PTHREAD_COND_INITIALIZER;
static int later_released;
#endif
static THREAD_RETURN run_later(void *unused) {
    (void)unused;
#ifdef _WIN32
    WaitForSingleObject(later_gate, INFINITE);
#else
    pthread_mutex_lock(&later_mutex);
    while (!later_released) pthread_cond_wait(&later_cond, &later_mutex);
    pthread_mutex_unlock(&later_mutex);
#endif
    later_callback(42);
    THREAD_END;
}
API void start_later(notify_callback cb) {
    later_callback = cb;
#ifdef _WIN32
    later_gate = CreateEvent(NULL, TRUE, FALSE, NULL);
#else
    pthread_mutex_lock(&later_mutex); later_released = 0; pthread_mutex_unlock(&later_mutex);
#endif
    later_thread = launch(run_later, NULL);
}
API void release_later(void) {
#ifdef _WIN32
    SetEvent(later_gate);
#else
    pthread_mutex_lock(&later_mutex); later_released = 1; pthread_cond_signal(&later_cond); pthread_mutex_unlock(&later_mutex);
#endif
}
API void join_later(void) {
    join(later_thread);
#ifdef _WIN32
    CloseHandle(later_gate);
#endif
}
