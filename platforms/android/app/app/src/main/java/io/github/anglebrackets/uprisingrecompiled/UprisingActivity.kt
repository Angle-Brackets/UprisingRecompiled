package io.github.anglebrackets.uprisingrecompiled

import android.app.ActivityManager
import android.app.Presentation
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Rect
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.display.DisplayManager
import android.hardware.input.InputManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.provider.OpenableColumns
import android.text.InputType
import android.util.Log
import android.view.Display
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import java.nio.ByteBuffer
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.FileProvider
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.google.androidgamesdk.GameActivity
import com.google.androidgamesdk.gametextinput.State as GameTextState
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.util.zip.ZipInputStream

class UprisingActivity : GameActivity(), SensorEventListener, InputManager.InputDeviceListener, DisplayManager.DisplayListener {

    private sealed class PickerRequest {
        data class Document(val requestId: Int, val subdirHint: String) : PickerRequest()
        object CustomDriver : PickerRequest()
    }

    private data class ExportRequest(
        val sourcePath: String,
        val suggestedName: String,
        val mimeType: String,
    )

    @Volatile
    private var activePicker: PickerRequest? = null

    @Volatile
    private var activeExport: ExportRequest? = null

    @Volatile
    private var gyroRequestedByGame: Boolean = false

    @Volatile
    private var imeActive: Boolean = false

    @Volatile
    private var usingExternalGyro: Boolean = false

    private var lastImeText: String = ""
    private var sensorManager: SensorManager? = null
    private var gyroSensor: Sensor? = null
    private var activeGyroManager: SensorManager? = null
    private var activeGyroDeviceId: Int = -1
    private var lastGyroTimestampNs: Long = 0L
    private var inputManager: InputManager? = null
    private var displayManager: DisplayManager? = null
    @Volatile
    private var secondaryDisplayMode: Int = 0
    private var secondaryPresentation: SecondaryScreenPresentation? = null

    private external fun nativeSetDataDir(path: String)
    private external fun nativeSetDriverDirs(nativeLibDir: String, driverTmpDir: String)
    private external fun nativeSetSafeInsets(left: Float, top: Float, right: Float, bottom: Float)
    private external fun nativeSetSecondaryDisplayInfo(connected: Boolean, width: Int, height: Int)
    private external fun nativeOnSecondaryTouch(down: Boolean, normX: Float, normY: Float)
    private external fun nativeSetLaunchRom(path: String)
    private external fun nativeSetRlSession(session: String?)
    private external fun nativeOnTextInput(text: String)
    private external fun nativeOnSpecialKey(code: Int)
    private external fun nativeOnImeDismissed()
    private external fun nativeSetGamepadConnected(connected: Boolean, name: String?)
    private external fun nativeOnGamepadButton(keycode: Int, down: Boolean)
    private external fun nativeOnGamepadAxes(
        lx: Float,
        ly: Float,
        rx: Float,
        ry: Float,
        l2: Float,
        r2: Float,
        hatX: Float,
        hatY: Float,
    )
    private external fun nativeOnGyroSample(gx: Float, gy: Float, gz: Float, dtSec: Float)
    private external fun nativeOnFilePicked(requestId: Int, path: String?)
    private external fun nativeSetCustomDriverResult(path: String?, name: String?)

    private val createDocumentLauncher =
        registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
            val req = activeExport
            activeExport = null
            val uri = result.data?.data
            if (req == null || result.resultCode != RESULT_OK || uri == null) {
                return@registerForActivityResult
            }
            Thread({
                try {
                    val src = File(req.sourcePath)
                    if (!src.isFile) {
                        Log.w(TAG, "exportFileToUser: missing source ${req.sourcePath}")
                        return@Thread
                    }
                    contentResolver.openOutputStream(uri, "wt")?.use { out ->
                        src.inputStream().use { inp -> inp.copyTo(out, 262_144) }
                    }
                    Log.i(TAG, "Exported ${req.suggestedName} to $uri")
                } catch (t: Throwable) {
                    Log.e(TAG, "exportFileToUser failed for ${req.suggestedName}", t)
                }
            }, "uprising-saf-export").start()
        }

    private val openMultipleDocumentsLauncher =
        registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris: List<Uri> ->
            val req = activePicker
            activePicker = null
            if (req == null) return@registerForActivityResult
            if (uris.isEmpty()) {
                when (req) {
                    is PickerRequest.Document -> nativeOnFilePicked(req.requestId, null)
                    is PickerRequest.CustomDriver -> nativeSetCustomDriverResult(null, null)
                }
                return@registerForActivityResult
            }
            Thread({
                when (req) {
                    is PickerRequest.Document -> {
                        val importedPath = if (uris.size == 1) {
                            importDocumentToAppDir(uris[0], req.subdirHint)
                        } else {
                            importDocumentsToBatchDir(uris, req.subdirHint)
                        }
                        nativeOnFilePicked(req.requestId, importedPath)
                    }
                    is PickerRequest.CustomDriver -> {
                        val (drvPath, drvName) = installCustomDriverFromUri(uris[0])
                        nativeSetCustomDriverResult(drvPath, drvName)
                    }
                }
            }, "uprising-saf-import-multi").start()
        }

    private val openDocumentLauncher =
        registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
            val req = activePicker
            activePicker = null
            if (req == null) return@registerForActivityResult
            if (uri == null) {
                when (req) {
                    is PickerRequest.Document -> nativeOnFilePicked(req.requestId, null)
                    is PickerRequest.CustomDriver -> nativeSetCustomDriverResult(null, null)
                }
                return@registerForActivityResult
            }
            Thread({
                when (req) {
                    is PickerRequest.Document -> {
                        val importedPath = importDocumentToAppDir(uri, req.subdirHint)
                        nativeOnFilePicked(req.requestId, importedPath)
                    }
                    is PickerRequest.CustomDriver -> {
                        val (drvPath, drvName) = installCustomDriverFromUri(uri)
                        nativeSetCustomDriverResult(drvPath, drvName)
                    }
                }
            }, "uprising-saf-import").start()
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        val dir = resolveAppDataDir()
        nativeSetDataDir(dir.absolutePath)
        val internalDriversDir = resolveInternalDriversDir()
        nativeSetDriverDirs(applicationInfo.nativeLibraryDir, internalDriversDir.absolutePath)
        handleLaunchIntent(intent)

        super.onCreate(savedInstanceState)

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        applyImmersiveMode()

        ViewCompat.setOnApplyWindowInsetsListener(window.decorView) { view, insets ->
            reportSafeInsets(insets)
            ViewCompat.onApplyWindowInsets(view, insets)
        }
        ViewCompat.requestApplyInsets(window.decorView)

        sensorManager = getSystemService(Context.SENSOR_SERVICE) as? SensorManager
        gyroSensor = sensorManager?.getDefaultSensor(Sensor.TYPE_GYROSCOPE)

        inputManager = getSystemService(Context.INPUT_SERVICE) as? InputManager
        inputManager?.registerInputDeviceListener(this, null)
        syncPhysicalGamepads()

        displayManager = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        displayManager?.registerDisplayListener(this, null)
        syncSecondaryDisplay()

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                nativeOnGamepadButton(KeyEvent.KEYCODE_BACK, true)
                nativeOnGamepadButton(KeyEvent.KEYCODE_BACK, false)
            }
        })
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleLaunchIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        applyImmersiveMode()
        reportSafeInsets(null)
        updateGyroRegistration(forceRebind = true)
        syncPhysicalGamepads()
        syncSecondaryDisplay()
    }

    override fun onPause() {
        if (imeActive) {
            imeActive = false
            lastImeText = ""
            nativeOnImeDismissed()
        }
        setGameTextInputSoftKeyboardActive(false)
        unregisterActiveGyro()
        dismissSecondaryPresentation()
        super.onPause()
    }

    override fun onDestroy() {
        inputManager?.unregisterInputDeviceListener(this)
        displayManager?.unregisterDisplayListener(this)
        dismissSecondaryPresentation()
        unregisterActiveGyro()
        super.onDestroy()
        if (isFinishing || !isChangingConfigurations) {
            // `winit` enforces a single EventLoop per OS process (`EventLoopError::RecreationAttempt`).
            // Posting process exit onto the main Looper lets `ActivityThread` complete the
            // `activityDestroyed` binder IPC cleanly, then exits the cached process so reopening
            // from the Android launcher always boots cleanly into a fresh process.
            android.os.Handler(android.os.Looper.getMainLooper()).post {
                android.os.Process.killProcess(android.os.Process.myPid())
            }
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            applyImmersiveMode()
            reportSafeInsets(null)
        }
    }

    override fun onInputDeviceAdded(deviceId: Int) {
        syncPhysicalGamepads()
        if (gyroRequestedByGame) {
            updateGyroRegistration(forceRebind = false)
        }
    }

    override fun onInputDeviceRemoved(deviceId: Int) {
        syncPhysicalGamepads()
        if (gyroRequestedByGame || activeGyroDeviceId == deviceId) {
            updateGyroRegistration(forceRebind = activeGyroDeviceId == deviceId)
        }
    }

    override fun onInputDeviceChanged(deviceId: Int) {
        syncPhysicalGamepads()
        if (gyroRequestedByGame) {
            updateGyroRegistration(forceRebind = false)
        }
    }

    override fun onDisplayAdded(displayId: Int) {
        syncSecondaryDisplay()
    }

    override fun onDisplayRemoved(displayId: Int) {
        syncSecondaryDisplay()
    }

    override fun onDisplayChanged(displayId: Int) {
        syncSecondaryDisplay()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK) {
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                nativeOnGamepadButton(KeyEvent.KEYCODE_BACK, true)
            } else if (event.action == KeyEvent.ACTION_UP) {
                nativeOnGamepadButton(KeyEvent.KEYCODE_BACK, false)
            }
            return true
        }
        val isGamepadKey = KeyEvent.isGamepadButton(event.keyCode) || isDpadKeyCode(event.keyCode)
        val fromGamepad = isGamepadSource(event.source) || KeyEvent.isGamepadButton(event.keyCode)
        if (fromGamepad && isGamepadKey) {
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                nativeOnGamepadButton(event.keyCode, true)
                return true
            }
            if (event.action == KeyEvent.ACTION_UP) {
                nativeOnGamepadButton(event.keyCode, false)
                return true
            }
            return true
        }
        if (!fromGamepad && imeActive) {
            when (event.keyCode) {
                KeyEvent.KEYCODE_DEL -> {
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        if (lastImeText.isNotEmpty()) {
                            val cut = lastImeText.offsetByCodePoints(lastImeText.length, -1)
                            lastImeText = lastImeText.substring(0, cut)
                            try {
                                setTextInputState(
                                    GameTextState(lastImeText, lastImeText.length, lastImeText.length, -1, -1)
                                )
                            } catch (_: Throwable) {
                            }
                        }
                        nativeOnSpecialKey(event.keyCode)
                    }
                    return true
                }
                KeyEvent.KEYCODE_ENTER,
                KeyEvent.KEYCODE_NUMPAD_ENTER,
                KeyEvent.KEYCODE_ESCAPE -> {
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        nativeOnSpecialKey(event.keyCode)
                    }
                    return true
                }
            }
            @Suppress("DEPRECATION")
            if (event.action == KeyEvent.ACTION_MULTIPLE) {
                val chars = event.characters
                if (!chars.isNullOrEmpty()) {
                    lastImeText += chars
                    try {
                        setTextInputState(
                            GameTextState(lastImeText, lastImeText.length, lastImeText.length, -1, -1)
                        )
                    } catch (_: Throwable) {
                    }
                    nativeOnTextInput(chars)
                    return true
                }
            }
            if (event.action == KeyEvent.ACTION_DOWN) {
                val unicode = event.unicodeChar
                if (unicode != 0 && (unicode and KeyCharacterMap.COMBINING_ACCENT) == 0 && !Character.isISOControl(unicode)) {
                    val text = String(Character.toChars(unicode))
                    if (text.isNotEmpty()) {
                        lastImeText += text
                        try {
                            setTextInputState(
                                GameTextState(lastImeText, lastImeText.length, lastImeText.length, -1, -1)
                            )
                        } catch (_: Throwable) {
                        }
                        nativeOnTextInput(text)
                        return true
                    }
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun stateChanged(newState: GameTextState?, dismissed: Boolean) {
        if (imeActive && newState != null) {
            syncImeStateDelta(newState.text ?: "")
        }
        if (dismissed) {
            imeActive = false
            lastImeText = ""
            nativeOnImeDismissed()
        }
        super.stateChanged(newState, dismissed)
    }

    override fun onEditorAction(actionCode: Int) {
        if (imeActive) {
            when (actionCode) {
                EditorInfo.IME_ACTION_DONE,
                EditorInfo.IME_ACTION_GO,
                EditorInfo.IME_ACTION_SEND,
                EditorInfo.IME_ACTION_NEXT,
                EditorInfo.IME_ACTION_SEARCH,
                EditorInfo.IME_ACTION_UNSPECIFIED -> nativeOnSpecialKey(KeyEvent.KEYCODE_ENTER)
            }
        }
        super.onEditorAction(actionCode)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (isJoystickSource(event.source) && event.action == MotionEvent.ACTION_MOVE) {
            val dev = event.device
            val lx = centeredAxis(event, dev, MotionEvent.AXIS_X)
            val ly = centeredAxis(event, dev, MotionEvent.AXIS_Y)
            val rx = centeredAxisFirst(event, dev, MotionEvent.AXIS_Z, MotionEvent.AXIS_RX)
            val ry = centeredAxisFirst(event, dev, MotionEvent.AXIS_RZ, MotionEvent.AXIS_RY)
            val l2 = maxOf(
                event.getAxisValue(MotionEvent.AXIS_LTRIGGER),
                event.getAxisValue(MotionEvent.AXIS_BRAKE),
            ).coerceIn(0f, 1f)
            val r2 = maxOf(
                event.getAxisValue(MotionEvent.AXIS_RTRIGGER),
                event.getAxisValue(MotionEvent.AXIS_GAS),
            ).coerceIn(0f, 1f)
            val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
            val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
            nativeOnGamepadAxes(lx, ly, rx, ry, l2, r2, hatX, hatY)
            return true
        }
        return super.onGenericMotionEvent(event)
    }

    override fun onSensorChanged(event: SensorEvent) {
        if (event.sensor.type != Sensor.TYPE_GYROSCOPE) return
        val ts = event.timestamp
        val prev = lastGyroTimestampNs
        lastGyroTimestampNs = ts
        if (prev == 0L || ts <= prev) return
        val dtSec = (ts - prev).toFloat() * 1e-9f
        if (dtSec <= 0f || dtSec > 0.25f) return

        val vx = event.values[0]
        val vy = event.values[1]
        val vz = event.values[2]
        val (pitchUp, yawRight, rollCw) = if (usingExternalGyro) {
            // Controller-space gyro axes (+X right, +Y up, +Z toward player) without screen rotation.
            Triple(vx, -vy, -vz)
        } else {
            remapGyroForDisplay(currentRotation(), vx, vy, vz)
        }
        nativeOnGyroSample(pitchUp, yawRight, rollCw, dtSec)
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit

    // Called from Rust JNI (`android_bridge.rs`)
    fun setGyroEnabled(enabled: Boolean) {
        gyroRequestedByGame = enabled
        runOnUiThread { updateGyroRegistration(forceRebind = false) }
    }

    private fun setGameTextInputSoftKeyboardActive(active: Boolean): Boolean {
        val sv = mSurfaceView ?: return false
        return try {
            val field = sv.javaClass.getDeclaredField("mInputConnection")
            field.isAccessible = true
            val conn = field.get(sv) as? com.google.androidgamesdk.gametextinput.InputConnection
            if (conn != null) {
                conn.setSoftKeyboardActive(active, 0)
                true
            } else {
                false
            }
        } catch (t: Throwable) {
            Log.w(TAG, "setGameTextInputSoftKeyboardActive($active) failed", t)
            false
        }
    }

    // Called from Rust JNI (`android_bridge.rs`)
    fun showSoftKeyboard(show: Boolean) {
        runOnUiThread {
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            if (show) {
                imeActive = true
                lastImeText = ""
                try {
                    // Use multi-line text input so Cheats and single-line fields alike work
                    // seamlessly with Gboard, SwiftKey, SwypeType, and clipboard paste.
                    setImeEditorInfoFields(
                        InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE,
                        EditorInfo.IME_ACTION_NONE,
                        EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN,
                    )
                    setTextInputState(GameTextState("", 0, 0, -1, -1))
                } catch (_: Throwable) {
                }
                val target: View = mSurfaceView ?: window.decorView
                target.isFocusable = true
                target.isFocusableInTouchMode = true
                target.requestFocus()
                // `GameActivity`'s `InputEnabledSurfaceView.onCreateInputConnection` returns null
                // unless `mInputConnection.setSoftKeyboardActive(true, 0)` is called first, which
                // is required for Gboard/SwypeType `commitText`/`setComposingText` to flow.
                val activated = setGameTextInputSoftKeyboardActive(true)
                if (!activated && imm != null) {
                    imm.restartInput(target)
                    if (!imm.showSoftInput(target, InputMethodManager.SHOW_IMPLICIT)) {
                        target.post { imm.showSoftInput(target, InputMethodManager.SHOW_IMPLICIT) }
                    }
                }
            } else {
                imeActive = false
                lastImeText = ""
                setGameTextInputSoftKeyboardActive(false)
                val target: View = currentFocus ?: mSurfaceView ?: window.decorView
                imm?.hideSoftInputFromWindow(target.windowToken, 0)
                applyImmersiveMode()
            }
        }
    }

    // Called from Rust JNI (`android_bridge.rs`)
    fun vibrateMs(ms: Int) {
        if (ms <= 0) return
        val duration = ms.coerceAtMost(500).toLong()
        try {
            val vibrator: Vibrator? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val vm = getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager
                vm?.defaultVibrator
            } else {
                @Suppress("DEPRECATION")
                getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
            }
            if (vibrator?.hasVibrator() == true) {
                vibrator.vibrate(
                    VibrationEffect.createOneShot(duration, VibrationEffect.DEFAULT_AMPLITUDE)
                )
            }
        } catch (t: Throwable) {
            Log.w(TAG, "vibrateMs($ms) failed", t)
        }
    }

    // Called from Rust JNI (`android_bridge.rs`)
    fun openSafDocument(requestId: Int, mimeFilter: String, subdirHint: String) {
        runOnUiThread {
            if (activePicker != null) return@runOnUiThread
            activePicker = PickerRequest.Document(requestId, subdirHint)
            val mimes = if (mimeFilter.startsWith("image/")) {
                arrayOf(mimeFilter)
            } else {
                arrayOf("*/*")
            }
            if (subdirHint == "save") {
                openMultipleDocumentsLauncher.launch(mimes)
            } else {
                openDocumentLauncher.launch(mimes)
            }
        }
    }

    // Called from Rust JNI (`android_bridge.rs`)
    fun pickCustomDriver() {
        runOnUiThread {
            if (activePicker != null) return@runOnUiThread
            activePicker = PickerRequest.CustomDriver
            openDocumentLauncher.launch(arrayOf("*/*"))
        }
    }

    // Called from Rust JNI (`android_bridge.rs`) — opens Android's native "Save As..."
    // document picker (ACTION_CREATE_DOCUMENT) so users can save backups or presets
    // straight to Downloads, Documents, or Drive (falls back to Share sheet if unavailable).
    fun exportFileToUser(sourcePath: String, suggestedName: String, mimeType: String) {
        runOnUiThread {
            val file = File(sourcePath)
            if (!file.isFile) {
                Log.w(TAG, "exportFileToUser: missing $sourcePath")
                return@runOnUiThread
            }
            if (activeExport != null) return@runOnUiThread
            val safeMime = mimeType.ifBlank { "application/octet-stream" }
            val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = safeMime
                putExtra(Intent.EXTRA_TITLE, suggestedName.ifBlank { file.name })
            }
            try {
                activeExport = ExportRequest(sourcePath, suggestedName.ifBlank { file.name }, safeMime)
                createDocumentLauncher.launch(intent)
            } catch (t: Throwable) {
                activeExport = null
                Log.w(TAG, "ACTION_CREATE_DOCUMENT unavailable, falling back to Share sheet", t)
                try {
                    val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
                    val share = Intent(Intent.ACTION_SEND).apply {
                        type = safeMime
                        putExtra(Intent.EXTRA_STREAM, uri)
                        putExtra(Intent.EXTRA_SUBJECT, suggestedName.ifBlank { file.name })
                        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    }
                    startActivity(Intent.createChooser(share, "Save ${suggestedName.ifBlank { file.name }}"))
                } catch (t2: Throwable) {
                    Log.e(TAG, "Fallback share failed for $sourcePath", t2)
                }
            }
        }
    }

    // Called from Rust JNI (`android_bridge.rs`)
    fun shareLogFile(path: String) {
        runOnUiThread {
            val file = File(path)
            if (!file.exists()) {
                Log.w(TAG, "shareLogFile: missing $path")
                return@runOnUiThread
            }
            val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
            val intent = Intent(Intent.ACTION_SEND).apply {
                type = "text/plain"
                putExtra(Intent.EXTRA_STREAM, uri)
                putExtra(Intent.EXTRA_SUBJECT, "Uprising Recompiled Diagnostic Log")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            startActivity(Intent.createChooser(intent, "Share zakuro.log"))
        }
    }

    // Called from Rust JNI (`android_bridge.rs`)
    fun copyToClipboard(text: String) {
        runOnUiThread {
            val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            cm?.setPrimaryClip(ClipData.newPlainText("UprisingRecompiled", text))
        }
    }

    // Called from Rust JNI (`android_bridge.rs`):
    // 0 = sensorLandscape, 1 = sensorPortrait, 2 = fullUser (auto-rotate / stacked portrait+landscape).
    fun setOrientationMode(mode: Int) {
        runOnUiThread {
            val target = when (mode) {
                1 -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                2 -> ActivityInfo.SCREEN_ORIENTATION_FULL_USER
                else -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            }
            if (requestedOrientation != target) {
                requestedOrientation = target
            }
        }
    }

    // Called from Rust JNI (`android_bridge.rs`):
    // 0 = Off, 1 = Bottom screen on 2nd display, 2 = Top screen on 2nd display.
    fun setSecondaryDisplayMode(mode: Int) {
        secondaryDisplayMode = mode
        runOnUiThread {
            syncSecondaryDisplay()
        }
    }

    // Called from Rust JNI (`android_bridge.rs`) on the render thread when dual-screen presentation is active.
    fun pushSecondaryScreenFrame(rgba: ByteArray, width: Int, height: Int) {
        secondaryPresentation?.presentRgba(rgba, width, height)
    }

    // Called from Rust JNI (`android_bridge.rs`) once `run_android` has cleanly unwound and
    // flushed saves/settings/pipeline cache. Closes the task so `onDestroy()` exits the process.
    fun finishAndExit() {
        runOnUiThread {
            if (!isFinishing && !isDestroyed) {
                try {
                    finishAndRemoveTask()
                } catch (_: Throwable) {
                    finish()
                }
            }
        }
    }

    // Called from Rust JNI (`android_bridge.rs`) on a background thread for GitHub Releases update checks.
    fun httpGetText(urlStr: String): String? {
        var conn: java.net.HttpURLConnection? = null
        return try {
            val url = java.net.URL(urlStr)
            conn = (url.openConnection() as java.net.HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 15_000
                readTimeout = 20_000
                instanceFollowRedirects = true
                setRequestProperty("Accept", "application/vnd.github+json")
                setRequestProperty("User-Agent", "UprisingRecompiled-Updater")
            }
            val code = conn.responseCode
            if (code !in 200..299) {
                Log.w(TAG, "httpGetText($urlStr) HTTP $code")
                return null
            }
            conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
        } catch (t: Throwable) {
            Log.w(TAG, "httpGetText($urlStr) failed", t)
            null
        } finally {
            conn?.disconnect()
        }
    }

    // Called from Rust JNI (`android_bridge.rs`) to open a URL (e.g. APK download or beta-builds page).
    fun openUrl(urlStr: String) {
        runOnUiThread {
            try {
                val intent = Intent(Intent.ACTION_VIEW, Uri.parse(urlStr)).apply {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                startActivity(intent)
            } catch (t: Throwable) {
                Log.w(TAG, "openUrl($urlStr) failed", t)
            }
        }
    }

    // Called from Rust JNI (`android_bridge.rs`) so the beta updater compares against this APK's
    // real install/update timestamp instead of `/system/bin/app_process64`.
    fun appInstalledUnixSecs(): Long {
        return try {
            val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                packageManager.getPackageInfo(
                    packageName,
                    android.content.pm.PackageManager.PackageInfoFlags.of(0),
                )
            } else {
                @Suppress("DEPRECATION")
                packageManager.getPackageInfo(packageName, 0)
            }
            (info.lastUpdateTime / 1000L).coerceAtLeast(0L)
        } catch (_: Throwable) {
            0L
        }
    }

    // Called from Rust JNI (`android_bridge.rs`) once the ROM icon is composed on the fly.
    // Updates the Android Recents / App Switcher card icon with Pit's composed ROM icon.
    fun setTaskIcon(rgba: ByteArray, width: Int, height: Int) {
        if (width <= 0 || height <= 0 || rgba.size < width * height * 4) return
        val copy = rgba.copyOf(width * height * 4)
        runOnUiThread {
            try {
                val bmp = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
                bmp.copyPixelsFromBuffer(ByteBuffer.wrap(copy))
                @Suppress("DEPRECATION")
                val desc = ActivityManager.TaskDescription(
                    getString(R.string.app_name),
                    bmp,
                    Color.rgb(15, 22, 48),
                )
                setTaskDescription(desc)
            } catch (t: Throwable) {
                Log.w(TAG, "setTaskIcon failed", t)
            }
        }
    }

    private fun findSecondaryDisplay(): Display? {
        val dm = displayManager ?: return null
        val primaryId = display?.displayId ?: Display.DEFAULT_DISPLAY
        val isRealExternal = { d: Display ->
            d.displayId != Display.DEFAULT_DISPLAY &&
                d.displayId != primaryId &&
                d.state != Display.STATE_OFF &&
                (d.flags and Display.FLAG_PRIVATE) == 0 &&
                !d.name.equals("scrcpy", ignoreCase = true)
        }
        val presentationDisplays = dm.getDisplays(DisplayManager.DISPLAY_CATEGORY_PRESENTATION)
        presentationDisplays.firstOrNull(isRealExternal)?.let { return it }
        return dm.displays.firstOrNull(isRealExternal)
    }

    private fun syncSecondaryDisplay() {
        val secondary = findSecondaryDisplay()
        if (secondary == null) {
            nativeSetSecondaryDisplayInfo(false, 0, 0)
            dismissSecondaryPresentation()
            return
        }
        val mode = secondary.mode
        val w = mode?.physicalWidth ?: 0
        val h = mode?.physicalHeight ?: 0
        nativeSetSecondaryDisplayInfo(true, w, h)
        if (secondaryDisplayMode == 0) {
            dismissSecondaryPresentation()
            return
        }
        val current = secondaryPresentation
        if (current != null && current.display.displayId == secondary.displayId && current.isShowing) {
            return
        }
        dismissSecondaryPresentation()
        try {
            val pres = SecondaryScreenPresentation(this, secondary) { down, nx, ny ->
                nativeOnSecondaryTouch(down, nx, ny)
            }
            pres.show()
            secondaryPresentation = pres
            Log.i(TAG, "Opened secondary 3DS screen presentation on display ${secondary.displayId} (${w}x${h})")
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to open secondary display presentation", t)
            secondaryPresentation = null
        }
    }

    private fun dismissSecondaryPresentation() {
        val pres = secondaryPresentation
        secondaryPresentation = null
        if (pres != null) {
            nativeOnSecondaryTouch(false, 0f, 0f)
            try {
                pres.dismiss()
            } catch (_: Throwable) {
            }
        }
    }

    private class SecondaryScreenPresentation(
        outerContext: Context,
        display: Display,
        private val onTouchNormalized: (down: Boolean, nx: Float, ny: Float) -> Unit,
    ) : Presentation(outerContext, display), SurfaceHolder.Callback {

        private var surfaceView: SurfaceView? = null
        @Volatile
        private var surfaceReady: Boolean = false
        private val drawLock = Any()
        private var reusableBitmap: Bitmap? = null
        private var reusableW: Int = 0
        private var reusableH: Int = 0
        private val srcRect = Rect()
        private val dstRect = Rect()
        private val paint = Paint(Paint.FILTER_BITMAP_FLAG)

        override fun onCreate(savedInstanceState: Bundle?) {
            super.onCreate(savedInstanceState)
            window?.let { w ->
                // Keep primary Activity focused so touching the secondary 3DS screen never
                // steals input focus or interrupts physical gamepad events.
                w.addFlags(
                    WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON or
                        WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                )
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                    w.attributes = w.attributes.apply {
                        layoutInDisplayCutoutMode =
                            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                    }
                }
                WindowCompat.setDecorFitsSystemWindows(w, false)
                WindowInsetsControllerCompat(w, w.decorView).apply {
                    hide(WindowInsetsCompat.Type.systemBars())
                    systemBarsBehavior =
                        WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                }
            }
            val view = SurfaceView(context)
            view.holder.addCallback(this)
            view.setOnTouchListener { _, ev ->
                handleTouch(ev)
                true
            }
            surfaceView = view
            setContentView(view)
        }

        override fun surfaceCreated(holder: SurfaceHolder) {
            surfaceReady = true
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            surfaceReady = width > 0 && height > 0
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) {
            synchronized(drawLock) {
                surfaceReady = false
            }
            onTouchNormalized(false, 0f, 0f)
        }

        private fun computeDstRect(viewW: Int, viewH: Int, imgW: Int, imgH: Int, out: Rect) {
            if (viewW <= 0 || viewH <= 0 || imgW <= 0 || imgH <= 0) {
                out.set(0, 0, viewW.coerceAtLeast(0), viewH.coerceAtLeast(0))
                return
            }
            val scale = minOf(viewW.toFloat() / imgW.toFloat(), viewH.toFloat() / imgH.toFloat())
            val dw = (imgW * scale).toInt().coerceAtLeast(1)
            val dh = (imgH * scale).toInt().coerceAtLeast(1)
            val left = (viewW - dw) / 2
            val top = (viewH - dh) / 2
            out.set(left, top, left + dw, top + dh)
        }

        private fun handleTouch(ev: MotionEvent) {
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_MOVE -> {
                    val left: Int
                    val top: Int
                    val w: Int
                    val h: Int
                    synchronized(drawLock) {
                        left = dstRect.left
                        top = dstRect.top
                        w = dstRect.width()
                        h = dstRect.height()
                    }
                    if (w > 0 && h > 0) {
                        val nx = ((ev.x - left) / w.toFloat()).coerceIn(0f, 1f)
                        val ny = ((ev.y - top) / h.toFloat()).coerceIn(0f, 1f)
                        onTouchNormalized(true, nx, ny)
                    }
                }
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_CANCEL -> {
                    onTouchNormalized(false, 0f, 0f)
                }
            }
        }

        fun presentRgba(rgba: ByteArray, width: Int, height: Int) {
            if (!surfaceReady || width <= 0 || height <= 0) return
            val expected = width * height * 4
            if (rgba.size < expected) return
            val holder = surfaceView?.holder ?: return
            synchronized(drawLock) {
                if (!surfaceReady) return
                var bmp = reusableBitmap
                if (bmp == null || reusableW != width || reusableH != height) {
                    bmp?.recycle()
                    bmp = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
                    reusableBitmap = bmp
                    reusableW = width
                    reusableH = height
                }
                bmp.copyPixelsFromBuffer(ByteBuffer.wrap(rgba, 0, expected))
                val canvas = try {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                        holder.lockHardwareCanvas()
                    } else {
                        holder.lockCanvas()
                    }
                } catch (_: Throwable) {
                    try {
                        holder.lockCanvas()
                    } catch (_: Throwable) {
                        null
                    }
                } ?: return
                try {
                    canvas.drawColor(Color.BLACK)
                    srcRect.set(0, 0, width, height)
                    computeDstRect(canvas.width, canvas.height, width, height, dstRect)
                    canvas.drawBitmap(bmp, srcRect, dstRect, paint)
                } finally {
                    try {
                        holder.unlockCanvasAndPost(canvas)
                    } catch (_: Throwable) {
                    }
                }
            }
        }

        override fun dismiss() {
            synchronized(drawLock) {
                surfaceReady = false
                reusableBitmap?.recycle()
                reusableBitmap = null
            }
            super.dismiss()
        }
    }

    private fun resolveAppDataDir(): File {
        val dir = getExternalFilesDir(null) ?: filesDir
        if (!dir.exists()) dir.mkdirs()
        return dir
    }

    private fun resolveInternalDriversDir(): File {
        // Custom Vulkan drivers and libadrenotools hooks MUST live on internal app storage
        // (`filesDir`), never on external storage (`getExternalFilesDir`) which is mounted `noexec`.
        return File(filesDir, "drivers").apply { mkdirs() }
    }

    private fun applyImmersiveMode() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
            }
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        WindowInsetsControllerCompat(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }
    }

    private fun reportSafeInsets(insets: WindowInsetsCompat?) {
        val resolved = insets ?: ViewCompat.getRootWindowInsets(window.decorView) ?: return
        val cutout = resolved.getInsets(WindowInsetsCompat.Type.displayCutout())
        val density = resources.displayMetrics.density.coerceAtLeast(1f)
        nativeSetSafeInsets(
            cutout.left / density,
            cutout.top / density,
            cutout.right / density,
            cutout.bottom / density,
        )
    }

    private fun syncImeStateDelta(newText: String) {
        val prev = lastImeText
        if (prev == newText) return
        var common = 0
        val minLen = minOf(prev.length, newText.length)
        while (common < minLen && prev[common] == newText[common]) {
            common++
        }
        if (common > 0 && common < prev.length && Character.isLowSurrogate(prev[common])) {
            common--
        }
        val deletions = prev.codePointCount(common, prev.length)
        repeat(deletions) {
            nativeOnSpecialKey(KeyEvent.KEYCODE_DEL)
        }
        if (common < newText.length) {
            nativeOnTextInput(newText.substring(common))
        }
        lastImeText = newText
    }

    private fun handleLaunchIntent(intent: Intent?) {
        if (intent == null) return
        intent.getStringExtra("RL_SESSION")?.trim()?.takeIf { it.isNotEmpty() }?.let { session ->
            nativeSetRlSession(session)
        }
        val dataUri = intent.data
        if (dataUri != null && dispatchLaunchUri(dataUri)) {
            return
        }
        for (key in LAUNCH_ROM_EXTRA_KEYS) {
            val raw = intent.getStringExtra(key)?.trim()?.takeIf { it.isNotEmpty() } ?: continue
            if (raw.startsWith("content://", ignoreCase = true) || raw.startsWith("file://", ignoreCase = true)) {
                if (dispatchLaunchUri(Uri.parse(raw))) {
                    return
                }
            } else {
                val file = File(raw)
                if (file.isFile && file.canRead()) {
                    nativeSetLaunchRom(file.absolutePath)
                    return
                }
                Log.w(TAG, "Launch intent extra '$key' points to unreadable file: $raw")
            }
        }
    }

    private fun dispatchLaunchUri(uri: Uri): Boolean {
        val scheme = uri.scheme?.lowercase()
        if (scheme == "content") {
            Thread({
                val importedPath = importDocumentToAppDir(uri, "rom")
                if (importedPath != null) {
                    nativeSetLaunchRom(importedPath)
                } else {
                    Log.w(TAG, "Failed to import launch intent content URI: $uri")
                }
            }, "uprising-intent-rom-import").start()
            return true
        }
        if (scheme == "file" || scheme == null) {
            val path = uri.path ?: return false
            val file = File(path)
            if (file.isFile && file.canRead()) {
                nativeSetLaunchRom(file.absolutePath)
                return true
            }
            Log.w(TAG, "Launch intent file URI is unreadable: $path")
        }
        return false
    }

    private fun findExternalGamepadGyro(): Triple<Int, SensorManager, Sensor>? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
        for (id in InputDevice.getDeviceIds()) {
            val dev = InputDevice.getDevice(id) ?: continue
            if (dev.isVirtual) continue
            val src = dev.sources
            val isPad = (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
            val isJoy = (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
            if (!isPad && !isJoy) continue
            val external = try {
                val sm = dev.sensorManager
                val gyro = sm.getDefaultSensor(Sensor.TYPE_GYROSCOPE)
                if (gyro != null) Triple(id, sm, gyro) else null
            } catch (t: Throwable) {
                Log.w(TAG, "Could not inspect gyroscope on input device ${dev.name}", t)
                null
            }
            if (external != null) return external
        }
        return null
    }

    private fun unregisterActiveGyro() {
        try {
            activeGyroManager?.unregisterListener(this)
        } catch (_: Throwable) {
        }
        activeGyroManager = null
        activeGyroDeviceId = -1
        usingExternalGyro = false
        lastGyroTimestampNs = 0L
    }

    private fun updateGyroRegistration(forceRebind: Boolean) {
        if (!gyroRequestedByGame) {
            unregisterActiveGyro()
            return
        }
        val external = findExternalGamepadGyro()
        if (external != null) {
            val (devId, sm, sensor) = external
            if (!forceRebind && usingExternalGyro && activeGyroDeviceId == devId && activeGyroManager === sm) {
                return
            }
            unregisterActiveGyro()
            if (sm.registerListener(this, sensor, SensorManager.SENSOR_DELAY_GAME)) {
                activeGyroManager = sm
                activeGyroDeviceId = devId
                usingExternalGyro = true
                Log.i(TAG, "Registered external controller gyroscope (deviceId=$devId, sensor=${sensor.name})")
                return
            }
        }
        val fallbackSm = sensorManager
        val fallbackSensor = gyroSensor
        if (!forceRebind && !usingExternalGyro && activeGyroManager === fallbackSm && activeGyroManager != null) {
            return
        }
        unregisterActiveGyro()
        if (fallbackSm != null && fallbackSensor != null) {
            if (fallbackSm.registerListener(this, fallbackSensor, SensorManager.SENSOR_DELAY_GAME)) {
                activeGyroManager = fallbackSm
                activeGyroDeviceId = -1
                usingExternalGyro = false
            }
        }
    }

    private fun syncPhysicalGamepads() {
        val ids = InputDevice.getDeviceIds()
        var foundName: String? = null
        for (id in ids) {
            val dev = InputDevice.getDevice(id) ?: continue
            if (dev.isVirtual) continue
            val src = dev.sources
            val isPad = (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
            val isJoy = (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
            if (isPad || isJoy) {
                foundName = dev.name
                break
            }
        }
        nativeSetGamepadConnected(foundName != null, foundName)
    }

    private fun queryDisplayName(uri: Uri): String {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) {
                    val raw = c.getString(idx)
                    if (!raw.isNullOrBlank()) return sanitizeFilename(raw)
                }
            }
        }
        return "picked_${System.currentTimeMillis()}"
    }

    private fun sanitizeFilename(name: String): String {
        val leaf = name.substringAfterLast('/').substringAfterLast('\\')
        return leaf.replace(Regex("[^A-Za-z0-9._-]"), "_").ifBlank { "file.bin" }
    }

    private fun importDocumentToAppDir(uri: Uri, subdirHint: String): String? {
        return try {
            val safeSubdir = subdirHint.replace(Regex("[^A-Za-z0-9_-]"), "").ifBlank { "misc" }
            val destDir = File(resolveAppDataDir(), "imported/$safeSubdir").apply { mkdirs() }
            val filename = queryDisplayName(uri)
            val destFile = File(destDir, filename)
            val tmpFile = File(destDir, "$filename.tmp")
            contentResolver.openInputStream(uri)?.use { input ->
                FileOutputStream(tmpFile).use { output ->
                    input.copyTo(output, 262_144)
                }
            } ?: return null
            if (destFile.exists()) destFile.delete()
            if (!tmpFile.renameTo(destFile)) {
                tmpFile.copyTo(destFile, overwrite = true)
                tmpFile.delete()
            }
            destFile.absolutePath
        } catch (t: Throwable) {
            Log.e(TAG, "SAF import failed for $uri", t)
            null
        }
    }

    private fun importDocumentsToBatchDir(uris: List<Uri>, subdirHint: String): String? {
        return try {
            val safeSubdir = subdirHint.replace(Regex("[^A-Za-z0-9_-]"), "").ifBlank { "misc" }
            val parentDir = File(resolveAppDataDir(), "imported/$safeSubdir").apply { mkdirs() }
            parentDir.listFiles { f -> f.isDirectory && f.name.startsWith("batch-") }?.forEach { old ->
                old.deleteRecursively()
            }
            val batchDir = File(parentDir, "batch-${System.currentTimeMillis()}").apply { mkdirs() }
            var copied = 0
            for (uri in uris) {
                val filename = queryDisplayName(uri)
                val destFile = File(batchDir, filename)
                val tmpFile = File(batchDir, "$filename.tmp")
                try {
                    contentResolver.openInputStream(uri)?.use { input ->
                        FileOutputStream(tmpFile).use { output ->
                            input.copyTo(output, 262_144)
                        }
                    } ?: continue
                    if (destFile.exists()) destFile.delete()
                    if (!tmpFile.renameTo(destFile)) {
                        tmpFile.copyTo(destFile, overwrite = true)
                        tmpFile.delete()
                    }
                    copied++
                } catch (t: Throwable) {
                    tmpFile.delete()
                    Log.w(TAG, "SAF multi-import skipped $uri", t)
                }
            }
            if (copied > 0) {
                batchDir.absolutePath
            } else {
                batchDir.deleteRecursively()
                null
            }
        } catch (t: Throwable) {
            Log.e(TAG, "SAF multi-import failed", t)
            null
        }
    }

    private fun markDriverSoReadOnly(file: File) {
        // Android 14+ Safer Dynamic Code Loading rejects writable `.so` files in app data dirs.
        file.setReadable(true, false)
        file.setExecutable(true, false)
        file.setWritable(false, false)
    }

    private fun installCustomDriverFromUri(uri: Uri): Pair<String?, String?> {
        return try {
            val driversRoot = resolveInternalDriversDir()
            val stagingDir = File(driversRoot, "active.tmp").apply {
                if (exists()) deleteRecursively()
                mkdirs()
            }
            val activeDir = File(driversRoot, "active")
            val displayName = queryDisplayName(uri)
            val tmpInput = File(driversRoot, "upload.tmp")
            contentResolver.openInputStream(uri)?.use { input ->
                FileOutputStream(tmpInput).use { output -> input.copyTo(output, 65_536) }
            } ?: return Pair(null, "Could not open driver stream")

            var metaName: String? = null
            var expectedSoName: String? = null
            val extractedNames = mutableListOf<String>()

            if (displayName.endsWith(".so", ignoreCase = true)) {
                val safeSoName = sanitizeFilename(displayName)
                val stagedSo = File(stagingDir, safeSoName)
                if (!tmpInput.renameTo(stagedSo)) {
                    tmpInput.copyTo(stagedSo, overwrite = true)
                    tmpInput.delete()
                }
                extractedNames.add(safeSoName)
            } else {
                ZipInputStream(tmpInput.inputStream().buffered()).use { zip ->
                    var entry = zip.nextEntry
                    while (entry != null) {
                        val rawName = entry.name.substringAfterLast('/').substringAfterLast('\\')
                        if (!entry.isDirectory && rawName.isNotBlank() && rawName != "." && rawName != "..") {
                            if (rawName.equals("meta.json", ignoreCase = true)) {
                                val jsonStr = zip.readBytes().toString(Charsets.UTF_8)
                                val json = JSONObject(jsonStr)
                                metaName = json.optString("name").takeIf { it.isNotBlank() }
                                expectedSoName = json.optString("libraryName").takeIf { it.isNotBlank() }
                            } else if (rawName.endsWith(".so", ignoreCase = true)) {
                                // Preserve the real soname and extract companion `.so` libs alongside it.
                                val safeSoName = sanitizeFilename(rawName)
                                val outFile = File(stagingDir, safeSoName)
                                FileOutputStream(outFile).use { out -> zip.copyTo(out, 65_536) }
                                extractedNames.add(safeSoName)
                            }
                        }
                        zip.closeEntry()
                        entry = zip.nextEntry
                    }
                }
                tmpInput.delete()
            }

            if (extractedNames.isEmpty()) {
                stagingDir.deleteRecursively()
                return Pair(null, "No .so library found inside driver package")
            }

            val sanitizedExpected = expectedSoName?.let { sanitizeFilename(it) }
            val chosenSoName =
                extractedNames.firstOrNull { sanitizedExpected != null && it == sanitizedExpected }
                    ?: extractedNames.firstOrNull { sanitizedExpected != null && it.equals(sanitizedExpected, ignoreCase = true) }
                    ?: extractedNames.firstOrNull {
                        it.startsWith("vulkan.", ignoreCase = true) ||
                            it.startsWith("libvulkan", ignoreCase = true)
                    }
                    ?: extractedNames.first()

            if (activeDir.exists()) {
                activeDir.deleteRecursively()
            }
            if (!stagingDir.renameTo(activeDir)) {
                activeDir.mkdirs()
                for (name in extractedNames) {
                    val src = File(stagingDir, name)
                    val dst = File(activeDir, name)
                    src.copyTo(dst, overwrite = true)
                }
                stagingDir.deleteRecursively()
            }

            for (name in extractedNames) {
                markDriverSoReadOnly(File(activeDir, name))
            }
            val mainSo = File(activeDir, chosenSoName)
            Pair(mainSo.absolutePath, metaName ?: displayName)
        } catch (t: Throwable) {
            Log.e(TAG, "Failed to install custom driver", t)
            Pair(null, t.message ?: "Driver install failed")
        }
    }

    private fun currentRotation(): Int {
        @Suppress("DEPRECATION")
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            display?.rotation ?: windowManager.defaultDisplay.rotation
        } else {
            windowManager.defaultDisplay.rotation
        }
    }

    private fun remapGyroForDisplay(rotation: Int, vx: Float, vy: Float, vz: Float): Triple<Float, Float, Float> {
        return when (rotation) {
            Surface.ROTATION_90 -> Triple(-vy, -vx, -vz)
            Surface.ROTATION_270 -> Triple(vy, vx, -vz)
            Surface.ROTATION_180 -> Triple(-vx, vy, -vz)
            else -> Triple(vx, -vy, -vz)
        }
    }

    private fun isGamepadSource(source: Int): Boolean {
        return (source and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (source and InputDevice.SOURCE_DPAD) == InputDevice.SOURCE_DPAD ||
            (source and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
    }

    private fun isJoystickSource(source: Int): Boolean {
        return (source and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
    }

    private fun isDpadKeyCode(keyCode: Int): Boolean {
        return when (keyCode) {
            KeyEvent.KEYCODE_DPAD_UP,
            KeyEvent.KEYCODE_DPAD_DOWN,
            KeyEvent.KEYCODE_DPAD_LEFT,
            KeyEvent.KEYCODE_DPAD_RIGHT,
            KeyEvent.KEYCODE_DPAD_CENTER -> true
            else -> false
        }
    }

    private fun centeredAxis(event: MotionEvent, dev: InputDevice?, axis: Int): Float {
        val value = event.getAxisValue(axis)
        val flat = dev?.getMotionRange(axis, event.source)?.flat ?: 0.08f
        return if (kotlin.math.abs(value) <= flat) 0f else value.coerceIn(-1f, 1f)
    }

    private fun centeredAxisFirst(event: MotionEvent, dev: InputDevice?, primary: Int, fallback: Int): Float {
        val v1 = centeredAxis(event, dev, primary)
        return if (v1 != 0f) v1 else centeredAxis(event, dev, fallback)
    }

    companion object {
        private const val TAG = "UprisingActivity"
        private val LAUNCH_ROM_EXTRA_KEYS = arrayOf("ROM", "rom", "rom_path", "file", "path", "game")

        init {
            System.loadLibrary("uprising_android")
        }
    }
}
