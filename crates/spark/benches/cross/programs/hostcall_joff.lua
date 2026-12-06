jit.off()
local acc = 0.0
for i = 1, 10000000 do acc = acc + host.noop(1.0) end
print(string.format("%d", acc))
