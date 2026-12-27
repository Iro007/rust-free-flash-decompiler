package fixture {
    [Example(topic="flow")]
    public final class Flow {
        private var seed:int;
        public static const LIMIT:int = 50;

        public function Flow(value:int = 2) {
            seed = value;
        }

        public function get value():int {
            return seed;
        }

        public function set value(n:int):void {
            seed = n;
        }

        public function choose(n:int):String {
            if (n < 0) {
                return "negative";
            } else if (n == 0) {
                return "zero";
            }
            return "positive";
        }

        public static function clamp(n:int, min:int, max:int):int {
            return n < min ? min : (n > max ? max : n);
        }

        public function sum(n:int):int {
            var total:int = seed;
            for (var i:int = 0; i < n; i++) {
                total += i;
            }
            return total;
        }

        public function countdown(n:int):int {
            while (n > 0) {
                n -= 2;
            }
            return n;
        }

        public function grade(n:int):String {
            switch (n) {
                case 0: return "zero";
                case 1: return "one";
                case 2: return "two";
                default: return "many";
            }
        }

        public function between(n:int):Boolean {
            return n > 0 && n < LIMIT;
        }

        public function checked(n:int):int {
            try {
                if (n < 0) {
                    throw new Error("bad");
                }
                n += seed;
            } catch (error:Error) {
                n = -1;
            }
            return n;
        }

        public function makeAdder(n:int):Function {
            return function (x:int):int {
                return n + x;
            };
        }

        public function firstName(person:XML):String {
            return String(person..name[0].@first);
        }

        public function inspect(...items):Array {
            return [items.length, { value: seed, label: "ok" }];
        }
    }
}
