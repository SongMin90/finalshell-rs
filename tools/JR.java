import java.util.Random;
public class JR {
    public static void main(String[] a) {
        Random r = new Random(0);
        System.out.println(r.nextLong());
        System.out.println(r.nextLong());
        System.out.println(r.nextLong());
        Random r2 = new Random(123);
        System.out.println(r2.nextInt(127));
    }
}
