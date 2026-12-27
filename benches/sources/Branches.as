package fixture {
    public class Branches {
        private var visits:int = 0;

        public function walk(items:Array):int {
            var sum:int = 0;
            for each (var value:int in items) {
                sum += value;
            }
            for (var key:String in items) {
                sum += int(key);
            }
            return sum;
        }

        public function skip(limit:int):int {
            var count:int = 0;
            for (var i:int = 0; i < limit; ++i) {
                if (i == 3) continue;
                if (count > 16) break;
                count += i;
            }
            return count;
        }

        public function cleanup(value:int):int {
            try {
                if (value < 0) throw new Error("negative");
                visits += value;
            } finally {
                visits++;
            }
            return visits;
        }

        public function resolve(value:int):int {
            try {
                if (value < 0) throw new Error("negative");
                return value * value;
            } catch (err:Error) {
                return err.message.length;
            } finally {
                visits += 10;
            }
            return 0;
        }

        public function read():int {
            return visits;
        }

        public function readOrFail(input:Object):int {
            var result:int = 0;
            try {
                result = input.value;
            } catch (failure:Error) {
                return -1;
            }
            return result + 1;
        }

        public function translate(s:String):int {
            switch (s) {
                case "item": return 1;
                case "left":
                case "right": return 2;
                default: return 3;
            }
        }

        public function step(n:int):int {
            do {
                n -= 3;
            } while (n > 5);
            return n;
        }

        public function postfix(n:int):int {
            return n++ * 2 + n;
        }

        public function numeric(value:*):* {
            return ++value;
        }

        public function score(values:Array):int {
            var points:int = 0;
            for each (var item:String in values) {
                switch (item) {
                    case "first": points += 3; break;
                    case "second": points += 2; break;
                    default: points -= 1;
                }
                points += 10;
            }
            return points;
        }
    }
}
