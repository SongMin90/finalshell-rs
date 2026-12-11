import javax.crypto.Cipher;
import javax.crypto.SecretKey;
import javax.crypto.SecretKeyFactory;
import javax.crypto.spec.DESKeySpec;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.Base64;
import java.util.Random;
import java.util.regex.*;

/**
 * 批量解密 FinalShell 连接密码。
 * 用法: java DecodeAll <conn目录> [输出文件]
 * 输出每行: id<TAB>host<TAB>port<TAB>user<TAB>明文密码
 * 算法与 FinalShellDecodePass.java 完全一致（DES/ECB/PKCS5 + java.util.Random 派生密钥 + MD5）。
 */
public class DecodeAll {
    public static void main(String[] args) throws Exception {
        Path dir = Paths.get(args.length > 0 ? args[0] : "E:/finalshell/conn");
        StringBuilder out = new StringBuilder();
        Files.walk(dir).filter(p -> p.toString().endsWith("_connect_config.json")).sorted().forEach(p -> {
            try {
                String json = new String(Files.readAllBytes(p), StandardCharsets.UTF_8);
                String id = field(json, "id");
                String host = field(json, "host");
                String port = field(json, "port");
                String user = field(json, "user_name");
                String pw = field(json, "password");
                String plain = "";
                if (pw != null && !pw.isEmpty()) {
                    try { plain = decodePass(pw); } catch (Exception e) { plain = "<DECODE_FAIL:" + e.getMessage() + ">"; }
                }
                out.append(id).append('\t').append(host).append('\t').append(port).append('\t').append(user).append('\t').append(plain).append('\n');
            } catch (Exception e) {
                System.err.println("读取失败 " + p + ": " + e);
            }
        });
        if (args.length > 1) {
            Files.write(Paths.get(args[1]), out.toString().getBytes(StandardCharsets.UTF_8));
            System.out.println("已写入 " + args[1] + "，共 " + out.toString().split("\n").length + " 条");
        } else {
            System.out.print(out);
        }
    }

    static String field(String json, String key) {
        // 字符串字段
        Matcher m = Pattern.compile("\"" + Pattern.quote(key) + "\"\\s*:\\s*\"((?:[^\"\\\\]|\\\\.)*)\"").matcher(json);
        if (m.find()) return m.group(1).replace("\\\"", "\"").replace("\\\\", "\\");
        // 数字字段
        Matcher n = Pattern.compile("\"" + Pattern.quote(key) + "\"\\s*:\\s*([0-9]+)").matcher(json);
        if (n.find()) return n.group(1);
        return "";
    }

    public static byte[] desDecode(byte[] data, byte[] head) throws Exception {
        SecureRandom sr = new SecureRandom();
        DESKeySpec dks = new DESKeySpec(head);
        SecretKeyFactory keyFactory = SecretKeyFactory.getInstance("DES");
        SecretKey securekey = keyFactory.generateSecret(dks);
        Cipher cipher = Cipher.getInstance("DES");
        cipher.init(Cipher.DECRYPT_MODE, securekey, sr);
        return cipher.doFinal(data);
    }

    public static String decodePass(String data) throws Exception {
        if (data == null) return null;
        byte[] buf = Base64.getDecoder().decode(data);
        byte[] head = new byte[8];
        System.arraycopy(buf, 0, head, 0, head.length);
        byte[] d = new byte[buf.length - head.length];
        System.arraycopy(buf, head.length, d, 0, d.length);
        byte[] bt = desDecode(d, ranDomKey(head));
        return new String(bt, StandardCharsets.UTF_8);
    }

    static byte[] ranDomKey(byte[] head) {
        long ks = 3680984568597093857L / (long) (new Random((long) head[5])).nextInt(127);
        Random random = new Random(ks);
        int t = head[0];
        for (int i = 0; i < t; ++i) random.nextLong();
        long n = random.nextLong();
        Random r2 = new Random(n);
        long[] ld = new long[]{(long) head[4], r2.nextLong(), (long) head[7], (long) head[3], r2.nextLong(), (long) head[1], random.nextLong(), (long) head[2]};
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        DataOutputStream dos = new DataOutputStream(bos);
        for (long l : ld) {
            try { dos.writeLong(l); } catch (Exception e) { e.printStackTrace(); }
        }
        try { dos.close(); } catch (Exception e) { e.printStackTrace(); }
        return md5(bos.toByteArray());
    }

    public static byte[] md5(byte[] data) {
        try {
            MessageDigest m = MessageDigest.getInstance("MD5");
            m.update(data, 0, data.length);
            return m.digest();
        } catch (Exception e) {
            throw new RuntimeException(e);
        }
    }
}
