import fixture.Control;
var c:Control = new Control();
for each (var n:int in [-3, -2, -1, 0, 1, 2, 3, 4, 6, 7, 10, 18]) {
    print(n, c.shortCircuit(n), c.grid(n), c.fallthrough(n), c.caught(n));
}
