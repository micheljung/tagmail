package io.github.micheljung.tagmail

import android.app.Application
import io.github.micheljung.tagmail.push.LivenessJob
import io.github.micheljung.tagmail.push.PushGraph
import io.github.micheljung.tagmail.push.PushHooks

/** Attaches the push code to the shell; also runs in processes started only for a push or an action. */
class TagmailApp : Application() {
    override fun onCreate() {
        super.onCreate()
        ShellHooks.current = PushHooks(this)
        if (PushGraph.store(this).enabled) LivenessJob.schedule(this)
    }
}
