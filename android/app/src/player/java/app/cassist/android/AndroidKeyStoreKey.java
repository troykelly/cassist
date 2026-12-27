package app.cassist.android;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.io.IOException;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;

/** The key of the pairing file, which Android keeps and never hands out. Blocking, like the file. */
final class AndroidKeyStoreKey implements PairingFile.Key {
    private static final String STORE = "AndroidKeyStore", ALIAS = "cassist-pairing";

    @Override public SecretKey get(boolean create) throws GeneralSecurityException, IOException {
        var key = (SecretKey) open().getKey(ALIAS, null);
        if (key != null || !create) return key;
        var generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
        // No user authentication: the app connects again without a question. Android's default
        // stays on that the cipher makes every IV itself.
        generator.init(new KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }

    @Override public void delete() throws GeneralSecurityException, IOException {
        // Without asking containsAlias first, because it may say "no" after an error too. A missing key
        // should be no error here; that is from reading, and not yet tried on Android.
        open().deleteEntry(ALIAS);
    }

    private static KeyStore open() throws GeneralSecurityException, IOException {
        var store = KeyStore.getInstance(STORE);
        store.load(null);
        return store;
    }
}
