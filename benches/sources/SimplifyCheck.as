import fixture.Simplify;

var subject:Simplify = new Simplify();
print(subject.constant());
for each (var value:int in [0, 1, -1, 9, -14, 200, 2147483647, -2147483648]) {
    print(subject.run(value), subject.bits(value));
}
