package com.waboocast.tv

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import org.json.JSONArray
import org.json.JSONObject
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec

internal object TvIdentity {
    private const val ALIAS = "WabooCast-TV-v1"

    fun load(create: Boolean): KeyPair? {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        val entry = store.getEntry(ALIAS, null) as? KeyStore.PrivateKeyEntry
        if (entry != null) return KeyPair(entry.certificate.publicKey, entry.privateKey)
        if (!create) return null
        return KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").apply {
            initialize(KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .build())
        }.generateKeyPair()
    }

    fun publicKey(pair: KeyPair): JSONArray {
        val point = (pair.public as ECPublicKey).w
        val key = JSONArray().put(4)
        for (coordinate in listOf(point.affineX, point.affineY)) {
            val bytes = coordinate.toByteArray()
            for (i in bytes.size - 32 until bytes.size) {
                key.put(if (i < 0) 0 else bytes[i].toInt() and 255)
            }
        }
        return key
    }

    fun proof(pair: KeyPair, challenge: String): JSONObject {
        require(challenge.matches(Regex("[0-9a-f]{64}"))) { "Desafío de conexión inválido" }
        val signature = Signature.getInstance("SHA256withECDSA").run {
            initSign(pair.private)
            update("$ALIAS:$challenge".toByteArray())
            sign()
        }
        return JSONObject().put("key", publicKey(pair)).put("challenge", challenge)
            .put("signature", JSONArray(signature.map { it.toInt() and 255 }))
    }
}
