import javax.crypto.Cipher;
import javax.crypto.SecretKeyFactory;
import javax.crypto.spec.DESKeySpec;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.Base64;
import java.util.Random;

/** 生成合成测试密文（与 FinalShell 加密格式一致，密码为无害假值）。 */
public class GenFixture {
    public static void main(String[] args) throws Exception {
        String plain = "Test-Passw0rd!42";
        byte[] head = new byte[]{1, 2, 3, 4, 5, 6, 7, 8};
        byte[] key = ranDomKey(head);
        DESKeySpec dks = new DESKeySpec(key);
        SecretKeyFactory kf = SecretKeyFactory.getInstance("DES");
        Cipher cipher = Cipher.getInstance("DES/ECB/PKCS5Padding");
        cipher.init(Cipher.ENCRYPT_MODE, kf.generateSecret(dks), new SecureRandom());
        byte[] enc = cipher.doFinal(plain.getBytes("UTF-8"));
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        bos.write(head);
        bos.write(enc);
        System.out.println("CIPHER=" + Base64.getEncoder().encodeToString(bos.toByteArray()));
        System.out.println("PLAIN=" + plain);
        // 自校验：用 DecodeAll 解密应还原
        String roundtrip = DecodeAll.decodePass(Base64.getEncoder().encodeToString(bos.toByteArray()));
        System.out.println("ROUNDTRIP_OK=" + roundtrip.equals(plain));
    }

    static byte[] ranDomKey(byte[] head) throws Exception {
        long ks = 3680984568597093857L / (long) (new Random((long) head[5])).nextInt(127);
        Random random = new Random(ks);
        int t = head[0];
        for (int i = 0; i < t; ++i) random.nextLong();
        long n = random.nextLong();
        Random r2 = new Random(n);
        long[] ld = new long[]{(long) head[4], r2.nextLong(), (long) head[7], (long) head[3], r2.nextLong(), (long) head[1], random.nextLong(), (long) head[2]};
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        DataOutputStream dos = new DataOutputStream(bos);
        for (long l : ld) dos.writeLong(l);
        dos.close();
        MessageDigest m = MessageDigest.getInstance("MD5");
        return m.digest(bos.toByteArray());
    }
}
