#include <stdio.h>
#include <stdlib.h>
int main(void) {
  volatile int N = 5000000; int n = N; char *f = malloc(n + 1);
  for (int i = 0; i <= n; i++) f[i] = 1;
  f[0] = f[1] = 0;
  for (long i = 2; i * i <= n; i++) if (f[i]) for (long j = i * i; j <= n; j += i) f[j] = 0;
  int c = 0; for (int k = 0; k <= n; k++) c += f[k];
  printf("%d\n", c); free(f); return 0;
}
