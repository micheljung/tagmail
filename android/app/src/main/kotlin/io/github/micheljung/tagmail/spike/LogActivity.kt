package io.github.micheljung.tagmail.spike

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.os.Bundle
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.ComponentActivity

/** Shows the probe log; creates no WebView, so it never changes the recorded markers. */
class LogActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val text = Probe.read(this)
        val body = TextView(this).apply {
            setPadding(16, 16, 16, 16)
            setTextIsSelectable(true)
            this.text = text
        }
        val share = Button(this).apply {
            this.text = "Share log"
            setOnClickListener {
                val send = Intent(Intent.ACTION_SEND)
                    .setType("text/plain")
                    .putExtra(Intent.EXTRA_SUBJECT, "Tagmail spike log")
                    .putExtra(Intent.EXTRA_TEXT, Probe.read(this@LogActivity))
                startActivity(Intent.createChooser(send, "Share log"))
            }
        }
        val copy = Button(this).apply {
            this.text = "Copy"
            setOnClickListener {
                getSystemService(ClipboardManager::class.java)
                    .setPrimaryClip(ClipData.newPlainText("Tagmail spike log", Probe.read(this@LogActivity)))
                Toast.makeText(this@LogActivity, "Copied", Toast.LENGTH_SHORT).show()
            }
        }
        setContentView(
            LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                addView(
                    LinearLayout(this@LogActivity).apply {
                        addView(share)
                        addView(copy)
                    },
                )
                addView(ScrollView(this@LogActivity).apply { addView(body) }, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            },
        )
    }
}
