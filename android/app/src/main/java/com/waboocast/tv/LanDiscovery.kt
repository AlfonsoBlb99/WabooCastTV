package com.waboocast.tv

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.SocketTimeoutException
import java.nio.charset.StandardCharsets
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

class LanDiscovery {
    class ActiveSearch(
        private val cancelled: AtomicBoolean,
        private val socketRef: AtomicReference<DatagramSocket?>,
        private val stopNsd: () -> Unit,
    ) {
        fun cancel() {
            cancelled.set(true)
            stopNsd()
            try {
                socketRef.getAndSet(null)?.close()
            } catch (_: Exception) {
            }
        }
    }

    @Suppress("DEPRECATION")
    fun discover(context: Context, onResult: (Result<String>) -> Unit): ActiveSearch {
        val cancelled = AtomicBoolean(false)
        val delivered = AtomicBoolean(false)
        val socketRef = AtomicReference<DatagramSocket?>(null)
        val nsdManager = context.applicationContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
        val nsdListenerRef = AtomicReference<NsdManager.DiscoveryListener?>(null)

        fun stopNsd() {
            val listener = nsdListenerRef.getAndSet(null) ?: return
            try {
                nsdManager?.stopServiceDiscovery(listener)
            } catch (_: Exception) {
            }
        }

        fun complete(result: Result<String>) {
            if (cancelled.get() || !delivered.compareAndSet(false, true)) return
            stopNsd()
            try {
                socketRef.getAndSet(null)?.close()
            } catch (_: Exception) {
            }
            onResult(result)
        }

        if (nsdManager != null) {
            val discoveryListener = object : NsdManager.DiscoveryListener {
                override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                    stopNsd()
                }

                override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
                override fun onDiscoveryStarted(serviceType: String) {}
                override fun onDiscoveryStopped(serviceType: String) {}
                override fun onServiceLost(serviceInfo: NsdServiceInfo) {}

                override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                    if (cancelled.get() || delivered.get()) return
                    try {
                        nsdManager.resolveService(
                            serviceInfo,
                            object : NsdManager.ResolveListener {
                                override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {}

                                override fun onServiceResolved(info: NsdServiceInfo) {
                                    val host = info.host?.hostAddress ?: return
                                    val port = info.port
                                    if (port !in 1..65535) return
                                    val url = ServerProtocol.normalizeServerUrl("http://$host:$port").getOrNull()
                                    if (url != null) {
                                        complete(Result.success(url))
                                    }
                                }
                            },
                        )
                    } catch (_: Exception) {
                    }
                }
            }
            try {
                nsdListenerRef.set(discoveryListener)
                nsdManager.discoverServices(MDNS_SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, discoveryListener)
            } catch (_: Exception) {
                nsdListenerRef.set(null)
            }
        }

        val worker = Thread(
            {
                try {
                    val ds = DatagramSocket().apply {
                        broadcast = true
                        soTimeout = RECEIVE_TIMEOUT_MS
                    }
                    socketRef.set(ds)
                    if (cancelled.get() || delivered.get()) {
                        ds.close()
                        return@Thread
                    }

                    ds.use { activeSocket ->
                        val probeBytes = ServerProtocol.DISCOVERY_REQUEST.toByteArray(StandardCharsets.UTF_8)
                        val targets = collectBroadcastTargets()
                        val recvBuf = ByteArray(128)
                        val deadline = System.currentTimeMillis() + TOTAL_TIMEOUT_MS
                        var nextProbeAt = 0L

                        while (!cancelled.get() && !delivered.get() && System.currentTimeMillis() < deadline) {
                            val now = System.currentTimeMillis()
                            if (now >= nextProbeAt) {
                                for (target in targets) {
                                    if (cancelled.get() || delivered.get()) return@Thread
                                    try {
                                        val pkt = DatagramPacket(
                                            probeBytes,
                                            probeBytes.size,
                                            target,
                                            ServerProtocol.DISCOVERY_UDP_PORT,
                                        )
                                        activeSocket.send(pkt)
                                    } catch (_: Exception) {
                                    }
                                }
                                nextProbeAt = now + PROBE_INTERVAL_MS
                            }

                            try {
                                val reply = DatagramPacket(recvBuf, recvBuf.size)
                                activeSocket.receive(reply)
                                val payload = String(reply.data, reply.offset, reply.length, StandardCharsets.UTF_8)
                                val host = reply.address?.hostAddress.orEmpty()
                                val serverUrl = ServerProtocol.parseDiscoveryResponse(payload, host)
                                if (serverUrl != null) {
                                    complete(Result.success(serverUrl))
                                    return@Thread
                                }
                            } catch (_: SocketTimeoutException) {
                                // Keep listening until total timeout expires.
                            }
                        }

                        complete(Result.failure(IllegalStateException("Servidor no encontrado en la red local")))
                    }
                } catch (e: Exception) {
                    complete(Result.failure(e))
                }
            },
            "waboocast-lan-discovery",
        )
        worker.isDaemon = true
        worker.start()

        return ActiveSearch(cancelled, socketRef, ::stopNsd)
    }

    private fun collectBroadcastTargets(): List<InetAddress> {
        val targets = LinkedHashSet<InetAddress>()
        try {
            val interfaces = NetworkInterface.getNetworkInterfaces()
            while (interfaces != null && interfaces.hasMoreElements()) {
                val iface = interfaces.nextElement()
                if (!iface.isUp || iface.isLoopback) continue
                for (addr in iface.interfaceAddresses) {
                    val broadcast = addr.broadcast
                    if (broadcast is Inet4Address) {
                        targets.add(broadcast)
                    }
                }
            }
        } catch (_: Exception) {
        }
        try {
            targets.add(InetAddress.getByName("255.255.255.255"))
        } catch (_: Exception) {
        }
        return targets.toList()
    }

    companion object {
        private const val MDNS_SERVICE_TYPE = "_waboocast._tcp."
        private const val TOTAL_TIMEOUT_MS = 2_500L
        private const val PROBE_INTERVAL_MS = 800L
        private const val RECEIVE_TIMEOUT_MS = 350
    }
}
