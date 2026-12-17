package app.cassist.android;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.util.Arrays;
import java.util.Base64;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import org.json.JSONException;
import org.json.JSONObject;

final class CredentialStore {
    private static final String ALIAS = "cassist-local-credential-v1";
    private static final String FIELD = "verifiedEngine";
    private final SharedPreferences preferences;

    CredentialStore(Context context) {
        preferences = context.getSharedPreferences("lan-credential", Context.MODE_PRIVATE);
    }

    LanApi.Credential load() throws GeneralSecurityException, IOException, JSONException {
        String stored = preferences.getString(FIELD, null);
        if (stored == null) return null;
        if (stored.length() > 2048) throw new IOException("Invalid stored credential");
        byte[] bytes = Base64.getDecoder().decode(stored);
        if (bytes.length < 28) throw new IOException("Invalid stored credential");
        SecretKey key = (SecretKey) keyStore().getKey(ALIAS, null);
        if (key == null) {
            preferences.edit().remove(FIELD).apply();
            return null;
        }
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, bytes, 0, 12));
        byte[] plaintext = cipher.doFinal(bytes, 12, bytes.length - 12);
        try {
            JSONObject data = new JSONObject(new String(plaintext, StandardCharsets.UTF_8));
            Trust.Origin origin = Trust.Origin.parse(data.getString("origin"));
            String token = data.getString("token"), pin = data.getString("pin");
            Trust.secret(token); Trust.secret(pin);
            return new LanApi.Credential(origin, pin, token, data.getLong("expires"));
        } finally { Arrays.fill(plaintext, (byte) 0); }
    }

    void save(LanApi.Credential credential) throws GeneralSecurityException, IOException, JSONException {
        KeyStore store = keyStore();
        SecretKey key = (SecretKey) store.getKey(ALIAS, null);
        if (key == null) {
            KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
            generator.init(new KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build());
            key = generator.generateKey();
        }
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, key);
        byte[] plaintext = new JSONObject().put("origin", credential.origin().text).put("pin", credential.pin())
                .put("token", credential.token()).put("expires", credential.expires()).toString().getBytes(StandardCharsets.UTF_8);
        byte[] ciphertext;
        try { ciphertext = cipher.doFinal(plaintext); }
        finally { Arrays.fill(plaintext, (byte) 0); }
        byte[] iv = cipher.getIV();
        if (iv.length != 12) throw new IOException("Invalid credential encryption parameters");
        byte[] data = Arrays.copyOf(iv, iv.length + ciphertext.length);
        System.arraycopy(ciphertext, 0, data, iv.length, ciphertext.length);
        if (!preferences.edit().putString(FIELD, Base64.getEncoder().encodeToString(data)).commit())
            throw new IOException("Credential save failed");
    }

    void clear() throws GeneralSecurityException, IOException {
        // If the preference commit fails, deleting the key still makes the old
        // encrypted value irrecoverable. Treat that as a successful forget.
        if (!preferences.edit().remove(FIELD).commit()) keyStore().deleteEntry(ALIAS);
    }

    private KeyStore keyStore() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        return store;
    }
}
