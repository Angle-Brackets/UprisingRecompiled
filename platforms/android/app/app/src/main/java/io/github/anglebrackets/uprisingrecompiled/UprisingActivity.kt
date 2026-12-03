package io.github.anglebrackets.uprisingrecompiled

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.input.InputManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.util.Log
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.WindowManager
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.FileProvider
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.google.androidgamesdk.GameActivity
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.util.zip.ZipInputStream

class UprisingActivity : GameActivity(), SensorEventListener, InputManager.InputDeviceListener {

    private sealed class PickerRequest {
        data class Document(val requestId: Int, val subdirHint: String) : PickerRequest()
        object CustomDriver : PickerRequest()
    }

    @Volatile
    private var activePicker: PickerRequest? = null

    @Volatile
    private var gyroRequestedByGame: Boolean = false

    private var sensorManager: SensorManager? = null
    private var gyroSensor: Sensor? = null
    private var lastGyroTimestampNs: Long = 0L
    private var inputManager: InputManager? = null

    private external fun nativeSetDataDir(path: String)
    private external fun nativeSetDriverDirs(nativeLibDir: String, driverTmpDir: String)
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

        super.onCreate(savedInstanceState)

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        applyImmersiveMode()

        sensorManager = getSystemService(Context.SENSOR_SERVICE) as? SensorManager
        gyroSensor = sensorManager?.getDefaultSensor(Sensor.TYPE_GYROSCOPE)

        inputManager = getSystemService(Context.INPUT_SERVICE) as? InputManager
        inputManager?.registerInputDeviceListener(this, null)
        syncPhysicalGamepads()

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                nativeOnGamepadButton(KeyEvent.KEYCODE_BACK, true)
                nativeOnGamepadButton(KeyEvent.KEYCODE_BACK, false)
            }
        })
    }

    override fun onResume() {
        super.onResume()
        applyImmersiveMode()
        updateGyroRegistration()
        syncPhysicalGamepads()
    }

    override fun onPause() {
        sensorManager?.unregisterListener(this)
        lastGyroTimestampNs = 0L
        super.onPause()
    }

    override fun onDestroy() {
        inputManager?.unregisterInputDeviceListener(this)
        sensorManager?.unregisterListener(this)
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            applyImmersiveMode()
        }
    }

    override fun onInputDeviceAdded(deviceId: Int) = syncPhysicalGamepads()

    override fun onInputDeviceRemoved(deviceId: Int) = syncPhysicalGamepads()

    override fun onInputDeviceChanged(deviceId: Int) = syncPhysicalGamepads()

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
        return super.dispatchKeyEvent(event)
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
        val (pitchUp, yawRight, rollCw) = remapGyroForDisplay(currentRotation(), vx, vy, vz)
        nativeOnGyroSample(pitchUp, yawRight, rollCw, dtSec)
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit

    // Called from Rust JNI (`android_bridge.rs`)
    fun setGyroEnabled(enabled: Boolean) {
        gyroRequestedByGame = enabled
        runOnUiThread { updateGyroRegistration() }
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
            openDocumentLauncher.launch(mimes)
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
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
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

    private fun updateGyroRegistration() {
        sensorManager?.unregisterListener(this)
        lastGyroTimestampNs = 0L
        if (gyroRequestedByGame && gyroSensor != null) {
            sensorManager?.registerListener(this, gyroSensor, SensorManager.SENSOR_DELAY_GAME)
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

        init {
            System.loadLibrary("uprising_android")
        }
    }
}
