package org.mediavault.consumer

import android.app.Application
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.CoreInitCoordinator
import org.mediavault.shared.MvException

/**
 * Single-process core init (P0.1):
 * Schedules StreamBridgeCore startup off the Android main thread via [CoreInitCoordinator]
 * while preserving [core] / [initError] / [ensureInitialized] contracts.
 */
class SbApp : Application() {
    val appScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    val coordinator: CoreInitCoordinator<SbAndroidCore> by lazy {
        CoreInitCoordinator(
            scope = appScope,
            isLive = { it.isInitialized },
            factory = {
                val dataDir = getDir("sb-data", MODE_PRIVATE).absolutePath
                SbAndroidCore(dataDir)
            },
        )
    }

    val core: SbAndroidCore?
        get() = coordinator.currentCore

    val initError: MvException?
        get() = coordinator.currentError

    override fun onCreate() {
        super.onCreate()
        coordinator.ensureStartedAsync("Opening StreamBridge catalog and playback engine…")
    }

    suspend fun awaitCore(): SbAndroidCore? = coordinator.awaitCore()

    fun ensureInitialized(): SbAndroidCore? {
        coordinator.ensureStartedAsync("Retrying StreamBridge startup…")
        return try {
            coordinator.currentCore
        } catch (e: MvException) {
            null
        }
    }
}

