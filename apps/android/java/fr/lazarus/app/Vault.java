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
 * Encrypts what would open more than Lazarus (Google cookies) with a key that Android's Keystore never lets
 * out: copied elsewhere, the file can't be read.
 */
final class Vault {
    private static final String KEY = "lazarus-secrets";
    private static final String MODE = "AES/GCM/NoPadding";
    private static final int IV = 12;

    private Vault() {}

    private static KeyStore key_store() throws GeneralSecurityException, java.io.IOException {
        KeyStore k = KeyStore.getInstance("AndroidKeyStore");
        k.load(null);
        return k;
    }

    static synchronized String seal(String plain) throws GeneralSecurityException, java.io.IOException {
        Key k = key_store().getKey(KEY, null);
        if (k == null) {
            KeyGenerator g = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder(KEY, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build());
            k = g.generateKey();
        }
        // The Keystore itself draws a new vector for each encryption.
        Cipher c = Cipher.getInstance(MODE);
        c.init(Cipher.ENCRYPT_MODE, k);
        byte[] code = c.doFinal(plain.getBytes(StandardCharsets.UTF_8));
        byte[] everything = Arrays.copyOf(c.getIV(), IV + code.length);
        System.arraycopy(code, 0, everything, IV, code.length);
        return Base64.encodeToString(everything, Base64.NO_WRAP);
    }

    static synchronized String open(String sealed) throws GeneralSecurityException, java.io.IOException {
        byte[] everything = Base64.decode(sealed, Base64.NO_WRAP);
        Key k = key_store().getKey(KEY, null);
        if (k == null || everything.length <= IV) return null;
        Cipher c = Cipher.getInstance(MODE);
        c.init(Cipher.DECRYPT_MODE, k, new GCMParameterSpec(128, everything, 0, IV));
        return new String(c.doFinal(everything, IV, everything.length - IV), StandardCharsets.UTF_8);
    }
}
