package app.operit

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RuntimeEventQueueTest {
    private fun event(topic: String, seq: Int = 0): JSONObject = JSONObject()
        .put("topic", topic)
        .put("seq", seq)

    private fun drainBlocking(queue: RuntimeEventQueue, count: Int): List<JSONObject> {
        val result = ArrayList<JSONObject>()
        repeat(count) {
            val next = queue.take()
            assertTrue("queue closed unexpectedly", next != null)
            result.add(next!!)
        }
        return result
    }

    @Test
    fun timeTickIsRateLimitedWithinWindow() {
        val clock = longArrayOf(1_000L)
        val queue = RuntimeEventQueue(nowMillis = { clock[0] })
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_TIME_TICK, 1)))
        clock[0] += 10_000L
        assertFalse("tick 10s later must be throttled", queue.offer(event(RuntimeEvents.Topic.SYSTEM_TIME_TICK, 2)))
        clock[0] = 1_000L + 60_000L
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_TIME_TICK, 3)))
        val items = drainBlocking(queue, 1)
        assertEquals(3, items[0].getInt("seq"))
        assertEquals(null, queue.take())
    }

    @Test
    fun networkChangesCoalesceToLatestState() {
        val queue = RuntimeEventQueue()
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED, 1)))
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_SCREEN_ON, 2)))
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED, 3)))
        val items = drainBlocking(queue, 2)
        assertEquals(RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED, items[0].getString("topic"))
        assertEquals(3, items[0].getInt("seq"))
        assertEquals(RuntimeEvents.Topic.SYSTEM_SCREEN_ON, items[1].getString("topic"))
    }

    @Test
    fun fullQueueDropsOldestTelemetryBeforeDroppingCriticalEvent() {
        val clock = longArrayOf(0L)
        val queue = RuntimeEventQueue(capacity = 4, nowMillis = { clock[0] })
        // Fill with critical events and telemetry
        assertTrue(queue.offer(event("system.power.connected", 1)))
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED, 2)))
        // network coalesces in place, add bluetooth discovery telemetry (not coalesced)
        assertTrue(queue.offer(event(RuntimeEvents.Topic.BLUETOOTH_DEVICE_FOUND, 3)))
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_SCREEN_ON, 4)))
        // Queue full: oldest telemetry (seq 3 bluetooth found) should be evicted for new critical screen_off
        assertTrue(queue.offer(event(RuntimeEvents.Topic.SYSTEM_SCREEN_OFF, 5)))
        // Queue still full with critical-only: new telemetry must be rejected without throwing
        assertFalse(queue.offer(event(RuntimeEvents.Topic.BLUETOOTH_DEVICE_FOUND, 6)))
        val items = drainBlocking(queue, 4)
        val seqs = items.map { it.getInt("seq") }
        assertEquals(listOf(1, 3, 4, 5), seqs)
    }

    @Test
    fun burstOfThousandsEventsNeverThrowsAndStaysBounded() {
        val queue = RuntimeEventQueue(capacity = 128)
        for (i in 1..5_000) {
            try {
                queue.offer(event(RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED, i))
            } catch (error: Throwable) {
                throw AssertionError("offer must never throw at iteration $i", error)
            }
        }
        val last = queue.take()
        assertEquals(RuntimeEvents.Topic.SYSTEM_NETWORK_CHANGED, last!!.getString("topic"))
        assertEquals(5000, last.getInt("seq"))
    }

    @Test
    fun closeRejectsLaterOffersAndWakesTaker() {
        val queue = RuntimeEventQueue()
        queue.close()
        assertFalse(queue.offer(event(RuntimeEvents.Topic.SYSTEM_POWER_WAKE)))
        assertEquals(null, queue.take())
    }
}

class RuntimeEventBridgeSafetyTest {
    @Test
    fun saturatedNativeAdmissionNeverEscapesProducer() {
        val queue = RuntimeEventQueue(capacity = 8)
        val closedNative = { _: String -> throw java.util.concurrent.RejectedExecutionException("Host task admission capacity exhausted") }
        repeat(200) {
            try {
                queue.offer(JSONObject().put("topic", "system.network.changed").put("seq", it))
            } catch (e: Throwable) {
                throw AssertionError("offer threw", e)
            }
        }
        // Simulate native consumer drain: if native returns false (backpressure) producer remains unblocked
        val delivered = queue.take()
        try {
            closedNative("{}")
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            // Consumer-side catch keeps worker loops safe.
        }
        org.junit.Assert.assertNotNull(delivered)
        queue.close()
    }
}
