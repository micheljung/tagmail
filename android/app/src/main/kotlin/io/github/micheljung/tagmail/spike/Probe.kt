package io.github.micheljung.tagmail.spike

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.os.Build
import android.os.Process
import android.os.SystemClock
import android.util.Log
import io.github.micheljung.tagmail.Api
import io.github.micheljung.tagmail.BuildConfig
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Process markers and the probe log. Lines carry presence, lengths, status
 * codes, ids and booleans only: never a cookie value, an endpoint path or mail content.
 */
object Probe {
    const val TAG = "TagmailSpike"
    const val CHANNEL = "spike"
    const val PREFS = "spike"
    private const val FILE = "probe.log"

    @Volatile
    var activityCreated = false

    @Volatile
    var webViewCreated = false

    @Volatile
    var appStartMs = 0L

    fun markers(): String =
        "activityCreated=$activityCreated webViewCreated=$webViewCreated " +
            "processAgeMs=${SystemClock.elapsedRealtime() - appStartMs} pid=${Process.myPid()}"

    fun userAgent(): String = Api.userAgent("TagmailSpike", BuildConfig.VERSION_NAME, Build.VERSION.RELEASE)

    private val time = SimpleDateFormat("yyyy-MM-dd HH:mm:ss.SSS", Locale.ROOT)

    @Synchronized
    fun log(context: Context, line: String) {
        Log.i(TAG, line)
        val stamped = "${time.format(Date())} $line\n"
        File(context.applicationContext.filesDir, FILE).appendText(stamped)
    }

    fun read(context: Context): String =
        File(context.applicationContext.filesDir, FILE).takeIf { it.exists() }?.readText() ?: "(empty)"
}

class SpikeApp : Application() {
    override fun onCreate() {
        super.onCreate()
        Probe.appStartMs = SystemClock.elapsedRealtime()
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(Probe.CHANNEL, "Spike", NotificationManager.IMPORTANCE_DEFAULT),
        )
        Probe.log(this, "process start ${Probe.markers()} sdk=${Build.VERSION.SDK_INT}")
    }
}
