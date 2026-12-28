
package org.mediavault.publisher

import android.app.Application
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.ffi

/** §K.3: single-process; the FFI runtime is created in Application.onCreate().
 *  The Rust init() enforces the libsql-before-rusqlite ordering internally.
 *  Durable state lives in filesDir/mv-data (K.6 matrix) — process-death safe. */
class MvApp : Application() {
    lateinit var core: MvAndroidCore
        private set

    override fun onCreate() {
        super.onCreate()
        val dataDir = getDir("mv-data", MODE_PRIVATE).absolutePath
        core = ffi { MvAndroidCore(dataDir) }
    }
}
