/* measure <resultfile> <cpu> argv... : runs argv pinned to <cpu> and writes
 * "wall cpu maxrss_kb status". Static and tiny, so the peak RSS that Linux
 * carries across fork+exec is negligible (unlike forking from Python). */
#define _GNU_SOURCE
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
  if (argc < 4) return 2;
  struct timespec a, b;
  clock_gettime(CLOCK_MONOTONIC, &a);
  pid_t pid = fork();
  if (pid == 0) {
    cpu_set_t s;
    CPU_ZERO(&s);
    CPU_SET(atoi(argv[2]), &s);
    sched_setaffinity(0, sizeof s, &s);
    execvp(argv[3], argv + 3);
    _exit(127);
  }
  int st;
  struct rusage ru;
  wait4(pid, &st, 0, &ru);
  clock_gettime(CLOCK_MONOTONIC, &b);
  FILE *f = fopen(argv[1], "w");
  fprintf(f, "%.6f %.6f %ld %d\n",
          (b.tv_sec - a.tv_sec) + (b.tv_nsec - a.tv_nsec) / 1e9,
          ru.ru_utime.tv_sec + ru.ru_utime.tv_usec / 1e6 + ru.ru_stime.tv_sec +
              ru.ru_stime.tv_usec / 1e6,
          ru.ru_maxrss, WIFEXITED(st) ? WEXITSTATUS(st) : 128);
  fclose(f);
  return 0;
}
