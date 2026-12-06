#include <stdio.h>
#include <stdlib.h>
typedef struct { long id; double x, y; } Item;
int main(void) {
  double total = 0; volatile int R = 20;
  for (int r = 0; r < R; r++) {
    Item **items = malloc(sizeof(Item*) * 200000);
    for (int i = 0; i < 200000; i++) { Item *it = malloc(sizeof(Item)); it->id = i; it->x = i * 0.5; it->y = r; items[i] = it; }
    double s = 0; for (int i = 0; i < 200000; i++) s += items[i]->x + items[i]->y + items[i]->id % 3;
    for (int i = 0; i < 200000; i++) free(items[i]);
    free(items); total += s;
  }
  printf("%ld\n", (long)total); return 0;
}
