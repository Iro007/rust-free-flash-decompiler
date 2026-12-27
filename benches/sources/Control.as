package fixture {
    public class Control {
        private var calls:int = 0;

        private function touch(v:int):Boolean {
            ++calls;
            return (v & 1) != 0;
        }

        public function shortCircuit(v:int):String {
            var ok:Boolean = (v > 0 && touch(v)) || (v < -1 && !touch(-v));
            return [ok, calls, v == 0 ? "zero" : touch(v) ? "odd" : "even", calls].join(":");
        }

        public function grid(n:int):int {
            var sum:int = 0;
            for (var i:int = 0; i < n; ++i) {
                for (var j:int = 0; j < i; ++j) {
                    if (j == 2) continue;
                    if (i + j > 11) break;
                    sum += i * j;
                }
            }
            return sum;
        }

        public function fallthrough(n:int):String {
            var s:String = "";
            switch (n) {
                case 0: s += "a";
                case 1: s += "b"; break;
                case 2:
                case 3: s += "c"; break;
                default: s += "d";
            }
            return s + "!";
        }

        public function caught(n:int):String {
            try {
                if (n == 0) throw new TypeError("zero");
                if (n < 0) throw new RangeError("negative");
                return String(n * 2);
            } catch (t:TypeError) {
                return "type:" + t.message;
            } catch (other:Error) {
                return "other:" + other.message;
            }
            return "unexpected";
        }
    }
}
