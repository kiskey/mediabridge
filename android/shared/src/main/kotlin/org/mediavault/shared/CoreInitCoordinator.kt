package org.mediavault.shared

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * Single-flight, non-blocking application startup coordinator (P0.1).
 * Keeps Application.onCreate() instantaneous on the UI main thread while
 * initializing the Rust/libsql/SQLite core off-thread on Dispatchers.IO.
 */
sealed interface CoreInitState<out T> {
    data object NotStarted : CoreInitState<Nothing>
    data class Initializing(val stage: String = "Starting local engine and storage…") : CoreInitState<Nothing>
    data class Ready<T>(val core: T) : CoreInitState<T>
    data class Error(val error: MvException) : CoreInitState<Nothing>
}

class CoreInitCoordinator<T : Any>(
    private val scope: CoroutineScope,
    private val isLive: (T) -> Boolean,
    private val factory: () -> T,
) {
    private val initMutex = Mutex()
    private val _state = MutableStateFlow<CoreInitState<T>>(CoreInitState.NotStarted)
    val state: StateFlow<CoreInitState<T>> = _state.asStateFlow()

    val currentCore: T?
        get() = (_state.value as? CoreInitState.Ready)?.core?.takeIf(isLive)

    val currentError: MvException?
        get() = (_state.value as? CoreInitState.Error)?.error

    fun ensureStartedAsync(initialStage: String = "Opening local storage and engine…") {
        val current = _state.value
        if (current is CoreInitState.Ready && isLive(current.core)) return
        if (current is CoreInitState.Initializing) return
        scope.launch(Dispatchers.IO) {
            runInitLocked(initialStage)
        }
    }

    fun retry() {
        val current = _state.value
        if (current is CoreInitState.Ready && isLive(current.core)) return
        scope.launch(Dispatchers.IO) {
            if (_state.value is CoreInitState.Error) {
                _state.value = CoreInitState.Initializing("Retrying startup…")
            }
            runInitLocked("Retrying startup…")
        }
    }

    suspend fun awaitCore(): T? {
        currentCore?.let { return it }
        ensureStartedAsync()
        val terminal = _state.first { it is CoreInitState.Ready || it is CoreInitState.Error }
        return (terminal as? CoreInitState.Ready)?.core?.takeIf(isLive)
    }

    private suspend fun runInitLocked(stage: String) {
        initMutex.withLock {
            val existing = (_state.value as? CoreInitState.Ready)?.core
            if (existing != null && isLive(existing)) return
            _state.value = CoreInitState.Initializing(stage)
            try {
                val created = ffi { factory() }
                _state.value = CoreInitState.Ready(created)
            } catch (e: MvException) {
                _state.value = CoreInitState.Error(e)
            }
        }
    }
}

