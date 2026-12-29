package org.mediavault.consumer

import android.app.Application
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.MvException
import org.mediavault.shared.ffi

/** §K.3: single-process core init; durable state in filesDir/sb-data.
 *  The local HTTP server runs as a foreground service while enabled. */
class SbApp : Application() {
    @Volatile
    var core: SbAndroidCore? = null
        private set

    @Volatile
    var initError: MvException? = null
        private set

    override fun onCreate() {
        super.onCreate()
        ensureInitialized()
    }

    @Synchronized
    fun ensureInitialized(): SbAndroidCore? {
        core?.takeIf { it.isInitialized }?.let { return it }
        return try {
            val dataDir = getDir("sb-data", MODE_PRIVATE).absolutePath
            val instance = ffi { SbAndroidCore(dataDir) }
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
