package org.mediavault.publisher

import android.app.Application
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.MvException
import org.mediavault.shared.ffi

/** §K.3: single-process; the FFI runtime is created in Application.onCreate().
 *  The Rust init() enforces the libsql-before-rusqlite ordering internally.
 *  Durable state lives in filesDir/mv-data (K.6 matrix) — process-death safe. */
class MvApp : Application() {
    @Volatile
    var core: MvAndroidCore? = null
        private set

    @Volatile
    var initError: MvException? = null
        private set

    override fun onCreate() {
        super.onCreate()
        ensureInitialized()
    }

    @Synchronized
    fun ensureInitialized(): MvAndroidCore? {
        core?.takeIf { it.isInitialized }?.let { return it }
        return try {
            val dataDir = getDir("mv-data", MODE_PRIVATE).absolutePath
            val instance = ffi { MvAndroidCore(dataDir) }
            core = instance
            initError = null
            instance
        } catch (e: MvException) {
            core = null
            initError = e
            null
        }
    }
}
