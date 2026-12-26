package app.operit

import android.util.Log
import org.json.JSONObject
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * Bounded, coalescing ingress queue for Android host events.
 *
 * Producers (BroadcastReceiver / ConnectivityThread / Activity callbacks) only touch an in-memory
 * lock and never cross JNI or occupy Host executor capacity. A dedicated consumer drains events
 * and forwards them to native fire-and-forget delivery.
 */
class RuntimeEventQueue(
    private val capacity: Int = 512,
    private val nowMillis: () -> Long = { System.currentTimeMillis() },
) {
    companion object {
        private const val TAG = "RuntimeEventQueue"
        const val TIME_TICK_INTERVAL_MS: Long = 55_000L
        private val NON_CRITICAL_TOPICS = setOf(
            RuntimeEvents.Topic.SYSTEM_TIME_TICK,
            RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED,
            RuntimeEvents.Topic.BLUETOOTH_DEVICE_FOUND,
        )
    }

    private val lock = Object()
    private val pending = ArrayList<JSONObject>()
    private var closed = false
    private var lastTickMillis = Long.MIN_VALUE
    private val droppedCount = AtomicLong(0)

    /** Thread-safe non-blocking offer that coalesces telemetry and preserves critical state. */
    fun offer(event: JSONObject): Boolean = try {
        offerInternal(event)
    } catch (error: Throwable) {
        reportDrop("offer failed: ${error.javaClass.simpleName}: ${error.message}")
        false
    }

    private fun offerInternal(event: JSONObject): Boolean {
        val topic = event.optString("topic", "")
        val now = nowMillis()
        synchronized(lock) {
            if (closed) return false
            if (topic == RuntimeEvents.Topic.SYSTEM_TIME_TICK) {
                if (lastTickMillis != Long.MIN_VALUE && now - lastTickMillis < TIME_TICK_INTERVAL_MS) {
                    droppedCount.incrementAndGet()
                    return false
                }
                val existing = pending.indexOfFirst {
                    it.optString("topic") == RuntimeEvents.Topic.SYSTEM_TIME_TICK
                }
                if (existing >= 0) {
                    pending[existing] = event
                } else {
                    pending.add(event)
                }
                lastTickMillis = now
                lock.notify()
                return true
            }

            if (topic == RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED) {
                val existing = pending.indexOfLast {
                    it.optString("topic") == RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED
                }
                if (existing >= 0) {
                    pending[existing] = event
                    lock.notify()
                    return true
                }
            }

            if (pending.size < capacity) {
                pending.add(event)
                lock.notify()
                return true
            }

            val isCritical = topic !in NON_CRITICAL_TOPICS
            if (isCritical) {
                val victim = pending.indexOfFirst {
                    it.optString("topic") in NON_CRITICAL_TOPICS
                }
                if (victim >= 0) {
                    pending.removeAt(victim)
                    pending.add(event)
                    droppedCount.incrementAndGet()
                    lock.notify()
                    return true
                }
            }
            reportDrop("capacity full (topic=$topic, critical=$isCritical)")
            return false
        }
    }

    /** Blocks up to 500ms for the next event; returns null when closed and empty. */
    fun take(): JSONObject? {
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(500)
        synchronized(lock) {
            while (pending.isEmpty()) {
                if (closed) return null
                val remaining = deadline - System.nanoTime()
                if (remaining <= 0) return null
                try {
                    TimeUnit.NANOSECONDS.timedWait(lock, remaining)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    return null
                }
            }
            return pending.removeAt(0)
        }
    }

    /** Closes admission and wakes any waiting consumer thread. */
    fun close() {
        synchronized(lock) {
            closed = true
            pending.clear()
            lock.notifyAll()
        }
    }

    private fun reportDrop(message: String) {
        val count = droppedCount.incrementAndGet()
        if (count <= 5 || count % 100L == 0L) {
            try {
                Log.w(TAG, "event dropped (#$count): $message")
            } catch (_: Throwable) {
                // Plain JVM unit tests do not have android.util.Log runtime.
            }
        }
    }
}
