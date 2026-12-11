#include <stdio.h>
#include <stdlib.h>
int main(void) {
  volatile long N = 200; long n = N;
  double *a = malloc(n * n * sizeof *a), *b = malloc(n * n * sizeof *b), *c = malloc(n * n * sizeof *c);
  for (long i = 0; i < n * n; i++) { a[i] = (double)(i % 17) * 0.5; b[i] = (double)(i % 13) - 6.0; c[i] = 0.0; }
  for (int r = 0; r < 3; r++)
    for (long i = 0; i < n; i++)
      for (long k = 0; k < n; k++) {
        double aik = a[i * n + k];
        for (long j = 0; j < n; j++) c[i * n + j] += aik * b[k * n + j];
      }
  double s = 0; for (long i = 0; i < n * n; i++) s += c[i];
  printf("%ld\n", (long)s); free(a); free(b); free(c); return 0;
}
