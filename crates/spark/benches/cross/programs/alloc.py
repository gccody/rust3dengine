class Item:
    __slots__ = ("id", "x", "y")
    def __init__(s, id, x, y): s.id, s.x, s.y = id, x, y
def main():
    total = 0.0
    for r in range(20):
        items = []
        for i in range(200000): items.append(Item(i, i * 0.5, float(r)))
        s = 0.0
        for it in items: s += it.x + it.y + it.id % 3
        total += s
    return int(total)
print(main())
