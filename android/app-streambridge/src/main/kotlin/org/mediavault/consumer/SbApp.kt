
package org.mediavault.consumer

import android.app.Application
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.ffi

/** §K.3: single-process core init; durable state in filesDir/sb-data.
 *  The local HTTP server runs as a foreground service while enabled. */
class SbApp : Application() {
    lateinit var core: SbAndroidCore
        private set

    override fun onCreate() {
        super.onCreate()
        core = ffi { SbAndroidCore(getDir("sb-data", MODE_PRIVATE).absolutePath) }
    }
}
