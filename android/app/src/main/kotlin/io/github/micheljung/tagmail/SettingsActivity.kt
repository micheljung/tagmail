package io.github.micheljung.tagmail

import android.Manifest
import android.app.AlertDialog
import android.content.SharedPreferences
import android.os.Build
import android.os.Bundle
import android.text.format.DateUtils
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.Switch
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import io.github.micheljung.tagmail.push.Background
import io.github.micheljung.tagmail.push.LivenessJob
import io.github.micheljung.tagmail.push.PushGraph
import org.unifiedpush.android.connector.UnifiedPush

/** Native notification settings: on/off, last push received, last error. No content. */
class SettingsActivity : ComponentActivity() {
    private val store by lazy { PushGraph.store(this) }
    private lateinit var toggle: Switch
    private lateinit var status: TextView
    private lateinit var message: TextView
    private var preview = true

    /** An error or hint from the last action; shown instead of the state line until the next action. */
    private var note: String? = null

    private val prefsListener = SharedPreferences.OnSharedPreferenceChangeListener { _, _ -> runOnUiThread { render() } }

    /** The enable flow is running (dialogs, permission, distributor): keep the switch on meanwhile. */
    private var enabling = false

    private val permission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) pickDistributor() else cancelEnable(getString(R.string.settings_permission_denied))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pad = (16 * resources.displayMetrics.density).toInt()
        toggle = Switch(this).apply { setText(R.string.settings_notifications) }
        status = TextView(this)
        message = TextView(this)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(toggle, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(status, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = pad })
            addView(message, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = pad })
        }
        setContentView(root)
        ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            v.setPadding(bars.left + pad, bars.top + pad, bars.right + pad, bars.bottom + pad)
            WindowInsetsCompat.CONSUMED
        }
    }

    override fun onStart() {
        super.onStart()
        // The endpoint arrives later, from the push service; follow the stored state.
        getSharedPreferences("push", MODE_PRIVATE).registerOnSharedPreferenceChangeListener(prefsListener)
    }

    override fun onStop() {
        getSharedPreferences("push", MODE_PRIVATE).unregisterOnSharedPreferenceChangeListener(prefsListener)
        super.onStop()
    }

    override fun onResume() {
        super.onResume()
        render()
    }

    private fun render() {
        toggle.setOnCheckedChangeListener(null)
        toggle.isChecked = store.enabled || enabling
        toggle.setOnCheckedChangeListener { _, on -> if (on) askPreview() else disable() }
        val last = store.lastPushAt.takeIf { it > 0 }
            ?.let { DateUtils.formatDateTime(this, it, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME) }
            ?: getString(R.string.settings_never)
        status.text = getString(R.string.settings_status, last, store.lastError ?: getString(R.string.settings_none))
        message.text = note ?: when {
            !store.enabled -> ""
            store.subscriptionId != null -> getString(R.string.settings_on)
            else -> getString(R.string.settings_registering)
        }
    }

    /** Asked once per enabling; kept locally so a re-created row keeps it. */
    private fun askPreview() {
        enabling = true
        AlertDialog.Builder(this)
            .setTitle(R.string.preview_title)
            .setMessage(R.string.preview_text)
            .setPositiveButton(R.string.preview_show) { _, _ -> preview = true; requestPermission() }
            .setNegativeButton(R.string.preview_hide) { _, _ -> preview = false; requestPermission() }
            .setOnCancelListener { cancelEnable(null) }
            .show()
    }

    private fun requestPermission() {
        if (Build.VERSION.SDK_INT >= 33) permission.launch(Manifest.permission.POST_NOTIFICATIONS) else pickDistributor()
    }

    private fun pickDistributor() {
        UnifiedPush.tryUseCurrentOrDefaultDistributor(this) { ok ->
            runOnUiThread {
                if (ok) enable() else cancelEnable(getString(R.string.settings_no_distributor))
            }
        }
    }

    private fun enable() {
        val chosen = preview
        note = null
        message.setText(R.string.settings_registering)
        LivenessJob.schedule(this)
        Background.run {
            val result = PushGraph.registration(this).enable(chosen)
            runOnUiThread {
                enabling = false
                note = when (result) {
                    is ApiResult.Ok -> null
                    ApiResult.SignedOut, is ApiResult.Gate -> getString(R.string.sign_in_title)
                    else -> getString(R.string.settings_failed, result.describe())
                }
                render()
            }
        }
    }

    private fun disable() {
        note = null
        LivenessJob.cancel(this)
        Background.run {
            PushGraph.registration(this).disable()
            runOnUiThread { render() }
        }
    }

    private fun cancelEnable(text: String?) {
        enabling = false
        note = text
        render()
    }
}
