#include <stdio.h>
#include <stdlib.h>
static void qsort_(long *a, long lo, long hi) {
  if (lo >= hi) return;
  long p = a[(lo + hi) / 2], i = lo, j = hi;
  while (i <= j) {
    while (a[i] < p) i++;
    while (a[j] > p) j--;
    if (i <= j) { long t = a[i]; a[i] = a[j]; a[j] = t; i++; j--; }
  }
  qsort_(a, lo, j); qsort_(a, i, hi);
}
int main(void) {
  volatile long N = 1000000; long n = N, s = 12345; long *a = malloc(n * sizeof *a);
  for (long i = 0; i < n; i++) { s = (s * 1103515245 + 12345) % 2147483648L; a[i] = s % 1000000; }
  qsort_(a, 0, n - 1);
  long check = 0; for (long i = 0; i < n; i++) check = (check * 31 + a[i]) % 1000000007;
  printf("%ld\n", check); free(a); return 0;
}
