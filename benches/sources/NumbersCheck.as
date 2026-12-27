import fixture.Numbers;
var n:Numbers = new Numbers();
print(n.constants());
for each (var v:Number in [0, -0.0, 1, -5.5, 42.25, NaN, Infinity, -Infinity, 4294967295]) {
    print(n.math(v), n.rotate(uint(v), 7), n.rotate(uint(v), 0));
    print(n.bounds(v, 0), n.bounds(v, -1.5), n.bounds(-1, v));
}
for each (var arg:* in [0, "0", false, true, "3", 3, null, undefined, NaN]) {
    print(n.compare(arg, 0), n.compare("3", arg), n.compare(arg, null));
}
