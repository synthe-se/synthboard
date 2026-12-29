package se.synthe.synthboard

import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.StateListDrawable
import android.net.Uri
import android.os.Bundle
import android.provider.Settings as AndroidSettings
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.SeekBar
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import se.synthe.synthboard.core.Event
import java.io.File
import java.io.FileOutputStream
import java.io.IOException

/** Keys shared by the settings screen and the keyboard. */
object Settings {
    const val HAPTICS = "haptics"
    const val TRAIL = "trail"
    const val HEIGHT = "height"
    const val FULL_HEIGHT = 100

    /** The usual height on a television, in percent: rows at a phone's height would take half the screen. */
    private const val TV_HEIGHT = 75
    const val QWERTY = "qwerty"
    const val TRACES = "traces"
    const val TONE = "tone"
    const val RECENTS = "recents"
    const val FILE = "emoji"
    const val SCREENSHOTS = "screenshots"
    const val NEURAL = "neural"
    const val AUTOCORRECT = "autocorrect"
    const val MEMORY_FILE = "memory.sealed"
    const val MEMORY_SECRET_FILE = "memory.key"
    const val MEMORY_PUBLIC_FILE = "memory.pub"
    const val DAMAGED_MEMORY_FILE = "memory.damaged"
    private const val TRACE_KEY_ASSET = "trace.pub"

    /** The owner's public key, which only a personal build carries. */
    fun traceKey(context: Context): String? = try {
        context.assets.open(TRACE_KEY_ASSET).use { it.readBytes().decodeToString() }
    } catch (_: IOException) {
        null
    }

    fun hasTraceKey(context: Context): Boolean = traceKey(context) != null

    /** A television: its keyboard is reached with a remote's arrows, from a sofa. */
    fun isTelevision(context: Context): Boolean = context.packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)

    /** The keyboard's height in percent, as the user set it or as suits the device. */
    fun height(context: Context, store: SharedPreferences): Int =
        store.getInt(HEIGHT, if (isTelevision(context)) TV_HEIGHT else FULL_HEIGHT)

    /** Where a file is written first, so that a cut leaves the old one whole. */
    fun temporary(name: String) = "$name.tmp"

    /** Replaces a personal file whole, or fails and leaves the old one. */
    fun writeFile(context: Context, name: String, bytes: ByteArray) {
        val written = File(context.filesDir, temporary(name))
        FileOutputStream(written).use { out ->
            out.write(bytes)
            // Without this a power cut can keep the rename and lose the bytes.
            out.fd.sync()
        }
        check(written.renameTo(File(context.filesDir, name)))
    }

    /** Every file holding something the keyboard learned or recorded, half-written ones too. */
    fun personalFiles(context: Context): List<File> =
        listOf(MEMORY_FILE, MEMORY_SECRET_FILE, MEMORY_PUBLIC_FILE, DAMAGED_MEMORY_FILE, TraceProvider.FILE)
            .flatMap { listOf(it, temporary(it)) }
            .map { File(context.filesDir, it) }
}

/**
 * The only settings surface: the app icon, or the gear in Android's keyboard
 * settings. Nothing about settings appears on the keyboard itself.
 */
open class SettingsActivity : Activity() {
    private val store by lazy { getSharedPreferences(Settings.FILE, Context.MODE_PRIVATE) }
    private lateinit var list: LinearLayout

    /**
     * On a television the screen follows the system's own settings there: a panel at the side, rows from edge to
     * edge, and the row in hand lit, since a remote has no finger to show where it is.
     */
    private val television by lazy { Settings.isTelevision(this) }
    private val palette by lazy { Palette(this) }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).toInt()

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        title = "Synthboard"
        list = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val gutter = if (television) 0 else dp(GUTTER_DP)
            setPadding(gutter, gutter, gutter, gutter)
        }
        setContentView(ScrollView(this).apply {
            filterTouchesWhenObscured = true
            setAccessibilityDataSensitive(View.ACCESSIBILITY_DATA_SENSITIVE_YES)
            if (television) setBackgroundColor(palette.background)
            addView(list)
        })
        if (television) {
            window.setLayout(dp(TV_PANEL_DP), ViewGroup.LayoutParams.MATCH_PARENT)
            window.setGravity(Gravity.END)
        }
    }

    override fun onResume() {
        super.onResume()
        list.removeAllViews()
        if (television) {
            list.addView(TextView(this).apply {
                text = title
                textSize = TV_TITLE_SP
                typeface = Typeface.DEFAULT_BOLD
                setTextColor(palette.text)
                setPadding(dp(TV_SIDE_DP), dp(TV_TITLE_TOP_DP), dp(TV_SIDE_DP), dp(TV_SIDE_DP))
            })
        }
        setup()
        typing()
        learned()
        action(R.string.third_party) { showThirdParty() }
        if (television) (0 until list.childCount).map(list::getChildAt).firstOrNull(View::isFocusable)?.requestFocus()
    }

    /** A row of the television's panel: as tall as the system's, lit from edge to edge when it is the one in hand. */
    private fun <T : View> T.forRemote(): T = apply {
        if (!television) return@apply
        setPadding(dp(TV_SIDE_DP), 0, dp(TV_SIDE_DP), 0)
        minimumHeight = dp(TV_ROW_DP)
        stateListAnimator = null
        (this as? TextView)?.let {
            it.minHeight = dp(TV_ROW_DP)
            it.textSize = TV_TEXT_SP
            it.isAllCaps = false
            it.typeface = Typeface.DEFAULT
            it.gravity = Gravity.START or Gravity.CENTER_VERTICAL
            it.setTextColor(palette.text)
        }
        background = StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_focused), ColorDrawable(palette.function))
            addState(intArrayOf(), ColorDrawable(Color.TRANSPARENT))
        }
    }

    /** A line that only says something. */
    private fun say(text: CharSequence) = TextView(this).apply {
        this.text = text
        if (television) {
            textSize = TV_NOTE_SP
            setPadding(dp(TV_SIDE_DP), dp(TV_NOTE_GAP_DP), dp(TV_SIDE_DP), dp(TV_NOTE_GAP_DP))
        }
    }.also(list::addView)

    /** The licences that travel with the code, a dialog so that no new component is exported. */
    private fun showThirdParty() {
        val notices = assets.open(THIRD_PARTY).use { it.readBytes().decodeToString() }
        AlertDialog.Builder(this).setTitle(R.string.third_party).setMessage(notices)
            .setPositiveButton(android.R.string.ok, null).show()
    }

    /** A place to type without leaving the app, while working on the keyboard. */
    private fun tryOut() = EditText(this).apply {
        setHint(R.string.try_out)
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or
            InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        minLines = TRY_OUT_LINES
        gravity = Gravity.TOP
        importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
    }

    private fun heading(text: Int) {
        list.addView(TextView(this).apply {
            setText(text)
            textSize = HEADING_SP
            val side = if (television) dp(TV_SIDE_DP) else 0
            setPadding(side, dp(GUTTER_DP), side, HEADING_GAP)
            if (television) {
                setTextColor(palette.accent)
                typeface = Typeface.DEFAULT_BOLD
            }
        })
    }

    private fun setup() {
        val manager = getSystemService(InputMethodManager::class.java)
        val enabled = manager.enabledInputMethodList.any { it.packageName == packageName }
        val current = AndroidSettings.Secure.getString(contentResolver, AndroidSettings.Secure.DEFAULT_INPUT_METHOD)
        if (enabled && current.orEmpty().startsWith(packageName)) return
        heading(R.string.setup)
        if (!enabled) {
            action(R.string.enable) {
                startActivity(Intent(AndroidSettings.ACTION_INPUT_METHOD_SETTINGS))
            }
        } else {
            action(R.string.choose) { manager.showInputMethodPicker() }
        }
    }

    private fun typing() {
        heading(R.string.typing)
        // A remote neither shakes under the thumb nor draws a line
        if (!television) {
            toggle(R.string.haptics, Settings.HAPTICS)
            toggle(R.string.trail, Settings.TRAIL)
        }
        toggle(R.string.qwerty, Settings.QWERTY, false)
        toggle(R.string.autocorrect, Settings.AUTOCORRECT)
        val label = say("")
        fun show(percent: Int) {
            label.text = getString(R.string.height, percent)
        }
        show(Settings.height(this, store))
        list.addView(SeekBar(this).apply {
            max = MAX_HEIGHT - MIN_HEIGHT
            progress = Settings.height(context, store) - MIN_HEIGHT
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(bar: SeekBar, value: Int, fromUser: Boolean) {
                    show(value + MIN_HEIGHT)
                    if (fromUser) store.edit().putInt(Settings.HEIGHT, value + MIN_HEIGHT).apply()
                }

                override fun onStartTrackingTouch(bar: SeekBar) = Unit
                override fun onStopTrackingTouch(bar: SeekBar) = Unit
            })
        }.forRemote())
    }

    private fun learned() {
        heading(R.string.learned)
        action(R.string.export) {
            startActivityForResult(
                Intent(Intent.ACTION_CREATE_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE)
                    .setType("text/tab-separated-values")
                    .putExtra(Intent.EXTRA_TITLE, getString(R.string.export_file)),
                EXPORT,
            )
        }
        action(R.string.import_words) {
            startActivityForResult(
                Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*"),
                IMPORT,
            )
        }
        action(R.string.erase) { eraseEverything() }
        // The traces are of a finger's gestures: a remote makes none
        if (Settings.hasTraceKey(this) && !television) {
            heading(R.string.development)
            list.addView(tryOut())
            toggle(R.string.record_traces, Settings.TRACES)
            toggle(R.string.screenshots, Settings.SCREENSHOTS, false)
            toggle(R.string.neural, Settings.NEURAL)
            val traces = TraceProvider.file(this)
            if (traces.length() >= TraceProvider.MAX_BYTES) {
                say(getText(R.string.traces_full))
            }
            action(R.string.send_traces) { sendTraces() }
            action(R.string.delete_traces) {
                traces.delete()
                say(getText(R.string.traces_deleted))
            }
        }
    }

    /**
     * Hands the sealed trace to Tailscale and no other app. The keyboard has no
     * network access of its own: the file only moves on this tap, and only the
     * owner's secret key can open it.
     */
    internal fun sendTraces() {
        val authority = TraceProvider.authority(this)
        val uri = Uri.Builder().scheme("content").authority(authority).path(TraceProvider.FILE).build()
        val share = Intent(Intent.ACTION_SEND)
            .setPackage(TAILSCALE)
            .setType(TraceProvider.TYPE)
            .putExtra(Intent.EXTRA_STREAM, uri)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        try {
            startActivity(share)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(this, R.string.no_tailscale, Toast.LENGTH_LONG).show()
        }
    }

    /**
     * The core forgets first, so a later hide has nothing to save, and the
     * files go on the I/O thread, after any save already queued.
     */
    private fun eraseEverything() {
        guarded { Core.keyboard.step(Event.ForgetAll) }
        val files = Settings.personalFiles(this)
        Core.onIo {
            files.forEach(File::delete)
            Vault.forget()
        }
        store.edit().remove(Settings.RECENTS).apply()
        say(getText(R.string.erased))
    }

    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        super.onActivityResult(request, result, data)
        val target: Uri = data?.data ?: return
        if (result != RESULT_OK) return
        when (request) {
            IMPORT -> onFile(R.string.import_done, R.string.import_failed) { importWords(target) }
            EXPORT -> onFile(R.string.export_done, R.string.export_failed) { exportWords(target) }
        }
    }

    /** Works on the I/O thread, after any save already queued, then says how it went. */
    private fun onFile(done: Int, failed: Int, work: () -> Unit) = Core.onIo {
        val message = if (runCatching(work).isSuccess) done else failed
        runOnUiThread { say(getText(message)) }
    }

    /** An export that fails must say so: Erase may come next. */
    private fun exportWords(target: Uri) {
        val sealed = File(filesDir, Settings.MEMORY_FILE).readBytes()
        val plain = Core.keyboard.openMemory(sealed, Vault.ofDevice().open(File(filesDir, Settings.MEMORY_SECRET_FILE).readBytes()))
        check(plain.isNotEmpty())
        // "wt" cuts a longer file that was there, where plain "w" may keep its end.
        checkNotNull(contentResolver.openOutputStream(target, "wt")).use { it.write(plain) }
        plain.fill(0)
    }

    /** Replaces memory with exported words. The keyboard must have opened once, for its keys. */
    private fun importWords(source: Uri) {
        val public = File(filesDir, Settings.MEMORY_PUBLIC_FILE).readBytes()
        val text = checkNotNull(contentResolver.openInputStream(source)).use { it.readBytes() }
        val sealed = Core.keyboard.importMemory(text, public)
        text.fill(0)
        check(sealed.isNotEmpty())
        Settings.writeFile(this, Settings.MEMORY_FILE, sealed)
    }

    private fun toggle(label: Int, key: String, default: Boolean = true) {
        list.addView(Switch(this).apply {
            setText(label)
            isChecked = store.getBoolean(key, default)
            setOnCheckedChangeListener { _: View, on: Boolean -> store.edit().putBoolean(key, on).apply() }
        }.forRemote())
    }

    private fun action(label: Int, run: () -> Unit) {
        list.addView(Button(this).apply {
            setText(label)
            setOnClickListener { run() }
        }.forRemote())
    }

    private companion object {
        const val EXPORT = 1
        const val IMPORT = 2
        const val TRY_OUT_LINES = 4
        const val GUTTER_DP = 20

        /** The television's panel as the system's settings have it there: 360 dp wide, 24 dp at its sides, rows of 56 dp. */
        const val TV_PANEL_DP = 360
        const val TV_SIDE_DP = 24
        const val TV_ROW_DP = 56

        /** The panel's title starts under the 48 dp that a television may cut off at its edge (overscan). */
        const val TV_TITLE_TOP_DP = 48
        const val TV_TITLE_SP = 24f

        /** A row's text and a note's, read from the sofa: the system's own sizes there. */
        const val TV_TEXT_SP = 16f
        const val TV_NOTE_SP = 14f
        const val TV_NOTE_GAP_DP = 8
        const val HEADING_SP = 15f
        const val HEADING_GAP = 8
        const val MIN_HEIGHT = 75
        const val MAX_HEIGHT = 125
        const val TAILSCALE = "com.tailscale.ipn"
        const val THIRD_PARTY = "third_party.txt"
    }
}
