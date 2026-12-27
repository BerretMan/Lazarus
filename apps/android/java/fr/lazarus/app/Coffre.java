package fr.lazarus.app;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.Key;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Chiffre ce qui ouvrirait plus que Lazarus (cookies Google) avec une clé que le Keystore d'Android ne laisse jamais
 * sortir : copié ailleurs, le fichier est illisible.
 */
final class Coffre {
    private static final String CLE = "lazarus-secrets";
    private static final String MODE = "AES/GCM/NoPadding";
    private static final int IV = 12;

    private Coffre() {}

    private static KeyStore magasin() throws GeneralSecurityException, java.io.IOException {
        KeyStore k = KeyStore.getInstance("AndroidKeyStore");
        k.load(null);
        return k;
    }

    static synchronized String sceller(String clair) throws GeneralSecurityException, java.io.IOException {
        Key k = magasin().getKey(CLE, null);
        if (k == null) {
            KeyGenerator g = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder(CLE, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build());
            k = g.generateKey();
        }
        // Le Keystore tire lui-même un vecteur neuf à chaque chiffrement.
        Cipher c = Cipher.getInstance(MODE);
        c.init(Cipher.ENCRYPT_MODE, k);
        byte[] code = c.doFinal(clair.getBytes(StandardCharsets.UTF_8));
        byte[] tout = Arrays.copyOf(c.getIV(), IV + code.length);
        System.arraycopy(code, 0, tout, IV, code.length);
        return Base64.encodeToString(tout, Base64.NO_WRAP);
    }

    static synchronized String ouvrir(String scelle) throws GeneralSecurityException, java.io.IOException {
        byte[] tout = Base64.decode(scelle, Base64.NO_WRAP);
        Key k = magasin().getKey(CLE, null);
        if (k == null || tout.length <= IV) return null;
        Cipher c = Cipher.getInstance(MODE);
        c.init(Cipher.DECRYPT_MODE, k, new GCMParameterSpec(128, tout, 0, IV));
        return new String(c.doFinal(tout, IV, tout.length - IV), StandardCharsets.UTF_8);
    }
}
