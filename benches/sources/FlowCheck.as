import fixture.Flow;

var subject:Flow = new Flow();
print(subject.value, Flow.LIMIT);
subject.value = 7;
for each (var n:int in [-4, 0, 1, 2, 5, 49, 50]) {
    print(n, subject.choose(n), Flow.clamp(n, -1, 3),
          subject.sum(n), subject.countdown(n), subject.grade(n),
          subject.between(n), subject.checked(n), subject.makeAdder(n)(3));
}
print(subject.firstName(<person><name first="Kay"/></person>));
var inspected:Array = subject.inspect(1, 2, 3);
print(inspected.length, inspected[0], inspected[1].value, inspected[1].label);
