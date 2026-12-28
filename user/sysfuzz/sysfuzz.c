/* sysfuzz - throws nonsense system calls at the kernel (only for test machines: it deletes and renames files it can reach)
   sysfuzz [SECONDS] [SEED] [PROGRAMS AT ONCE] [FIRST CALL] [LAST CALL]   (the last two: only these numbers, to find who did it)
   Every child makes thousands of random calls with values that are often wrong: bad pointers, huge sizes, open files of every
   kind, the wrong flags. Children may die. The kernel may not: no crash, no hang, no memory that never comes back. */
#include "../linuxtest/linux.h"

typedef struct { u64 calls, answered; u32 last[8]; long args[8][6]; } Shared; /* one for every child, read by the parent */

static u64 digits(const char *s) { u64 v = 0; while (*s >= '0' && *s <= '9') v = v * 10 + *s++ - '0'; return v; }
static u64 state;
static long first, last = 1000;
static u64 next(void) { state ^= state << 13; state ^= state >> 7; state ^= state << 17; return state; }
static u64 below(u64 n) { return next() % n; }

static u8 *arena;     /* 16 pages that can be written, then a hole */
#define ARENA 65536
static int fds[32], fd_count;
static void keep(long fd) { if (fd >= 0 && fd_count < 32) fds[fd_count++] = fd; }

static void open_things(void) {
    int two[2];
    keep(S3(2, here("data"), 0x42, 0644)); keep(S3(2, here("data"), 0, 0)); keep(S3(2, here("."), 0x10000, 0));
    if (!S1(22, two)) { keep(two[0]); keep(two[1]); }
    if (!S4(53, 1, 1, 0, two)) { keep(two[0]); keep(two[1]); }
    if (!S4(53, 1, 5, 0, two)) { keep(two[0]); keep(two[1]); }
    keep(S2(290, 0, 0x800)); keep(S2(283, 1, 0x800)); keep(S1(291, 0)); keep(S2(319, "m", 2));
    keep(S3(2, here("/dev/null"), 2, 0)); keep(S3(2, here("/dev/zero"), 2, 0)); keep(S3(2, here("/proc/self/maps"), 0, 0));
    keep(S3(2, here("/dev/ptmx"), 0x802, 0)); keep(S3(2, here("/dev/snd/pcmC0D0p"), 0x802, 0)); keep(S3(2, here("/dev/snd/pcmC0D0c"), 0x802, 0));
    keep(S3(2, here("/dev/snd/controlC0"), 0x802, 0)); keep(S3(2, here("/dev/dri/renderD128"), 0x802, 0));
    keep(S3(41, 2, 0x801, 0)); keep(S3(41, 2, 0x802, 0)); keep(S3(41, 10, 0x801, 0)); keep(S3(41, 1, 0x801, 0));
    keep(S2(434, S0(39), 0)); keep(S3(2, here("/proc/self"), 0x10000, 0));
}

/* fill a piece of the arena with things that look like something */
static void scribble(void) {
    static const char names[16][16] = {"data", "a", "b/c", ".", "..", "/", "", "/proc/self/exe", "/proc/self/fd/3", "/dev/tty", "/tmp", "/etc/shadow", "long", "sub", "sub/x", "/proc/self/mem"};
    u64 at = below(ARENA / 8) * 8, n = below(24);
    if (below(3) == 0) {
        const char *s = here(names[below(16)]);
        u64 i = 0;
        for (; s[i] && at + i < ARENA - 1; i++) arena[at + i] = s[i];
        arena[at + i] = 0;
        return;
    }
    for (u64 i = 0; i < n && at + i * 8 + 8 <= ARENA; i++) {
        u64 v;
        switch (below(8)) {
        case 0: v = next(); break;
        case 1: v = (u64)arena + below(ARENA); break;
        case 2: v = fd_count ? fds[below(fd_count)] : 0; break;
        case 3: v = (fd_count ? fds[below(fd_count)] : 0) | below(64) << 32; break;
        case 4: v = 1ull << below(64); break;
        case 5: v = -1ull; break;
        default: v = below(300);
        }
        *(u64 *)(arena + at + i * 8) = v;
    }
}

static long value(void) {
    static const u64 odd[] = {0, 1, 0xfff, 0x1000, 0x100000, 0x7fffffff, 0x80000000, 0xffffffff, 0x100000000, 0x7fffffffffffffff, 0x8000000000000000,
        0xffffffffffffffff, 0xfffffffffffff000, 0x400000000000, 0x3ffffffff000, 0x7ffffffff000, 0x800000000000, 0xffff800000000000, 0xb8000, 0xfee00000, 0x1000000};
    switch (below(12)) {
    case 0: case 1: case 2: return (long)(arena + (below(ARENA) & ~7ull));
    case 3: return (long)(arena + ARENA - below(64));   /* runs over the end */
    case 4: case 5: return fd_count ? fds[below(fd_count)] : 1;
    case 6: case 7: return below(16);
    case 8: return below(8192);
    case 9: return 1l << below(40) | (below(2) ? 1l << below(24) : 0);
    case 10: return odd[below(sizeof odd / 8)];
    default: return next() >> below(64);
    }
}

/* calls that only end or stop the tester itself, or could hit programs outside (kill) */
static int skip(long n) {
    static const u16 no[] = {15, 34, 60, 62, 129, 130, 200, 231, 234, 297, 424, 35, 230, 128};
    for (u64 i = 0; i < sizeof no / 2; i++) if (no[i] == n) return 1;
    return 0;
}

__attribute__((naked)) static void go_back(void) { __asm__("mov $15, %eax\n syscall"); }
static void nothing(int n) {}
/* a call that waits for something is woken every 5 ms, so the next one gets its turn */
static void never_wait(void) {
    struct { void *handler; long flags; void *restorer; u64 mask; } a = {(void *)here((char *)nothing), 0x04000000, (void *)here((char *)go_back), 0};
    S4(13, 14, &a, 0, 8);
    long every[4] = {0, 5000, 0, 5000};
    S3(38, 0, every, 0);
}

static void child(Shared *mine, u64 seed) {
    state = seed | 1;
    long quiet = S3(2, here("/dev/null"), 2, 0); /* nothing of this on the screen */
    for (int i = 0; i < 3; i++) S2(33, quiet, i);
    arena = (u8 *)S6(9, 0, ARENA + 4096, 3, 0x22, -1, 0);
    S2(11, arena + ARENA, 4096);
    open_things();
    for (int i = 0; i < 40; i++) scribble();
    long me = S0(39), group = S0(186), count = 0;
    never_wait();
    for (;;) {
        long n = below(12) == 0 ? 424 + below(40) : below(335), a[6];
        if (last < 1000) n = first + below(last - first + 1);
        if (skip(n)) continue;
        for (int i = 0; i < 6; i++) a[i] = value();
        if (n == 9 || n == 10 || n == 11 || n == 25) { if (a[0] >= (long)here((char *)child) - 200000 && a[0] < (long)here((char *)child) + 200000) continue; }
        u32 k = mine->calls++ % 8;
        mine->last[k] = n;
        for (int i = 0; i < 6; i++) mine->args[k][i] = a[i];
        long r = sys(n, a[0], a[1], a[2], a[3], a[4], a[5]);
        if (S0(39) != me || S0(186) != group) S1(60, 0);    /* a copy of us: enough */
        mine->answered++;
        if (r >= 3 && r < 1000 && (n == 2 || n == 32 || n == 41 || n == 43 || n == 257 || n == 288 || n == 292)) { if (fd_count < 32) keep(r); else S1(3, r); }
        if (below(6) == 0) scribble();
        if (++count % 64 == 0) never_wait(); /* it may have been turned off by one of the calls */
    }
}

static int run(int argc, char **argv) {
    u64 seconds = argc > 1 ? digits(argv[1]) : 30, seed = argc > 2 ? digits(argv[2]) : 1, many = argc > 3 ? digits(argv[3]) : 4;
    if (many > 16) many = 16;
    if (argc > 5) { first = digits(argv[4]); last = digits(argv[5]); }
    static long pid[16]; static u64 born[16]; static u32 ends[130];
    Shared *all = (Shared *)S6(9, 0, 65536, 3, 0x21, -1, 0);
    S2(83, here("/tmp/sysfuzz"), 0777); S1(80, here("/tmp/sysfuzz")); S2(83, here("sub"), 0777);
    long start[2], now[2], children = 0;
    u64 calls = 0;
    S2(228, 1, start);
    say("sysfuzz: seed "); number(seed); say("\n");
    for (;;) {
        S2(228, 1, now);
        int over = (u64)(now[0] - start[0]) >= seconds, left = 0;
        for (u64 i = 0; i < many; i++) {
            u64 ms = now[0] * 1000 + now[1] / 1000000;
            if (pid[i] > 0) {
                int st = 0;
                long r = S4(61, pid[i], &st, 1 | 0x40000000, 0);
                if (r == 0) { left++; if (over || ms > born[i] + 700) S2(62, pid[i], 9); continue; }
                if (r > 0) ends[(st & 127) ? (st & 127) : 0]++;
                if (all[i].answered < 1 << 28) calls += all[i].answered; /* a child may have written over its own counter */
                pid[i] = 0;
            }
            if (over) continue;
            all[i].calls = all[i].answered = 0;
            u64 s = seed * 1000003 + children++;
            s = (s ^ s >> 29) * 0x9E3779B97F4A7C15;
            long p = S0(57);
            if (p == 0) { S2(109, 0, 0); child(&all[i], s); }
            pid[i] = p; born[i] = ms;
        }
        if (over && !left) break;
        long nap[2] = {0, 10000000};
        S2(35, nap, 0);
    }
    while (S4(61, -1, 0, 1 | 0x40000000, 0) > 0) ;
    number(children); say(" programs, "); number(calls); say(" calls. Ended by:");
    for (int i = 0; i < 128; i++) if (ends[i]) { say(" "); if (i) { say("signal "); number(i); } else say("exit"); say(" x "); number(ends[i]); }
    say("\nthe kernel is still here\n");
    return 0;
}

__attribute__((used)) static void start(u64 *sp) { S1(231, run(sp[0], (char **)(sp + 1))); }
ENTRY
