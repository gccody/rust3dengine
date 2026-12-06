#include <stdio.h>
#include <stdlib.h>
typedef struct { double px, py, pz, vx, vy, vz; } P;
int main(void) {
  volatile int N = 10000; int n = N; P *ps = malloc(sizeof(P) * n);
  for (int i = 0; i < n; i++) { double f = i; ps[i] = (P){ __builtin_fmod(f,100.0), 10.0 + __builtin_fmod(f,7.0), __builtin_fmod(f,13.0), 1.0, 0.0, -1.0 }; }
  double dt = 0.016, gy = -9.8 * dt;
  for (int fr = 0; fr < 500; fr++) for (int i = 0; i < n; i++) {
    P *p = &ps[i]; p->vy += gy; p->px += p->vx*dt; p->py += p->vy*dt; p->pz += p->vz*dt;
    if (p->py < 0.0) { p->py = -p->py; p->vy = -p->vy * 0.8; }
  }
  double s = 0; for (int i = 0; i < n; i++) s += ps[i].px + ps[i].py + ps[i].pz;
  printf("%ld\n", (long)s); free(ps); return 0;
}
