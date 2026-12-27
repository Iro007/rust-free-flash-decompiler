package fixture {
    public final class Simplify {
        private var hits:int = 0;

        public function constant():String {
            var prefix:String = "open";
            var suffix:String = "source";
            if ((7 * 6) == 42) return prefix + "-" + suffix;
            hits += 100;
            return "never";
        }

        public function run(n:int):int {
            var state:int = 2;
            while (true) {
                switch (state) {
                    case 1:
                        hits += n;
                        state = 3;
                        break;
                    case 2:
                        if (n > 0) {
                            state = 1;
                        } else {
                            state = 3;
                        }
                        break;
                    case 3:
                        return hits;
                    default:
                        throw new Error("bad state");
                }
            }
            return 0;
        }

        public function bits(x:int):int {
            var IIIl1:int = (x | 0) ^ 0;
            return (IIIl1 << 0) & -1;
        }
    }
}
