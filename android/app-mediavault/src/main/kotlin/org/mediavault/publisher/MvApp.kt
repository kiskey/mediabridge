package org.mediavault.publisher

import android.app.Application
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.CoreInitCoordinator
import org.mediavault.shared.MvException

/**
 * Single-process application holder (P0.1):
 * Schedules Rust/libsql/SQLite initialization asynchronously on Dispatchers.IO
 * so Application.onCreate() never blocks the Android main thread.
 */
class MvApp : Application() {
    val appScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    val coordinator: CoreInitCoordinator<MvAndroidCore> by lazy {
        CoreInitCoordinator(
            scope = appScope,
            isLive = { it.isInitialized },
            factory = {
                val dataDir = getDir("mv-data", MODE_PRIVATE).absolutePath
                MvAndroidCore(dataDir)
            },
        )
    }

    val core: MvAndroidCore?
        get() = coordinator.currentCore

    val initError: MvException?
        get() = coordinator.currentError

    override fun onCreate() {
        super.onCreate()
        coordinator.ensureStartedAsync("Opening MediaVault library and database…")
    }

    suspend fun awaitCore(): MvAndroidCore? = coordinator.awaitCore()

    fun ensureInitialized(): MvAndroidCore? {
        coordinator.ensureStartedAsync("Retrying MediaVault startup…")
        return try {
            coordinator.currentCore
        } catch (e: MvException) {
            null
        }
    }
}

