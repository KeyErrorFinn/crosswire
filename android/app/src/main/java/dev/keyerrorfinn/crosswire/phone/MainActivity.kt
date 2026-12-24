package dev.keyerrorfinn.crosswire.phone

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.webkit.JavascriptInterface
import android.webkit.PermissionRequest
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher
import android.widget.FrameLayout
import android.widget.Toast
import androidx.webkit.WebViewAssetLoader
import com.google.android.gms.common.moduleinstall.ModuleInstall
import com.google.android.gms.common.moduleinstall.ModuleInstallRequest
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import org.json.JSONArray
import org.json.JSONObject

/**
 * A thin shell around the phone page (assets = the `phone-web` folder). The page does all the work
 * (pairing, WebRTC); this activity only provides what a web page cannot: runtime permissions for the
 * microphone and camera, the QR scanner, the foreground service that keeps streaming alive when the
 * screen is off, and the notification and Quick Settings buttons (passed to the page as
 * `window.onNativeAction("mute" | "stop")`).
 */
class MainActivity : Activity() {
    private lateinit var web: WebView
    private lateinit var root: FrameLayout
    private var pendingRequest: PermissionRequest? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        allowRotation(false)

        val debuggable = (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        WebView.setWebContentsDebuggingEnabled(debuggable)

        web = WebView(this)
        // The WebView sits in a padded frame: a WebView ignores its own padding.
        root = FrameLayout(this)
        root.addView(web, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
        setContentView(root)
        // Android 13+ delivers the back gesture to a registered callback and no longer calls onBackPressed().
        // Created here, inside the version check, so older phones never load a class they don't have.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                OnBackInvokedCallback { goBackInPage() },
            )
        }
        applySystemBars()
        // Android 15+ draws apps edge to edge: keep the page clear of the status bar, the navigation bar,
        // camera cut-outs and the keyboard.
        if (Build.VERSION.SDK_INT >= 30) {
            root.setOnApplyWindowInsetsListener { v, insets ->
                val b = insets.getInsets(
                    WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime()
                )
                v.setPadding(b.left, b.top, b.right, b.bottom)
                WindowInsets.CONSUMED
            }
        }
        web.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            mediaPlaybackRequiresUserGesture = false
            // The page (https, secure context for getUserMedia) talks ws:// to the PC on the LAN.
            mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
            allowFileAccess = false
        }

        // Serve the bundled page from https://appassets.androidplatform.net/ so it counts as a secure context.
        val loader = WebViewAssetLoader.Builder()
            .addPathHandler("/", WebViewAssetLoader.AssetsPathHandler(this))
            .build()
        web.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? =
                loader.shouldInterceptRequest(request.url)

            // The page never leaves the app: anything else would get the bridge and the microphone too.
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                if (request.url.toString() == PRIVACY_URL) openPrivacyPolicy()
                return !isOwnPage(request.url)
            }
        }
        web.webChromeClient = object : WebChromeClient() {
            override fun onPermissionRequest(request: PermissionRequest) {
                runOnUiThread { handleWebPermission(request) }
            }
        }
        web.addJavascriptInterface(Bridge(), "Android")
        StreamState.listener = { action ->
            runOnUiThread {
                web.evaluateJavascript("window.onNativeAction && window.onNativeAction(${JSONObject.quote(action)})", null)
            }
        }

        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), REQ_NOTIFICATIONS)
        }

        web.loadUrl(START_URL + linkQuery(intent))
    }

    /**
     * The set-up screen is upright. While connected the screen follows how the phone is held, also when the phone's own
     * auto-rotate is off, as in a camera app: sideways gives the PC a widescreen picture.
     */
    @SuppressLint("SourceLockedOrientationActivity")
    private fun allowRotation(on: Boolean) {
        requestedOrientation =
            if (on) ActivityInfo.SCREEN_ORIENTATION_SENSOR else ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
    }

    /** System bars blend into the page: its background colour, dark or light icons to match. */
    private fun applySystemBars() {
        val night = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
        val bg = getColor(R.color.page_background)
        web.setBackgroundColor(bg)
        root.setBackgroundColor(bg)
        window.decorView.setBackgroundColor(bg)
        if (Build.VERSION.SDK_INT < 35) {
            @Suppress("DEPRECATION")
            window.statusBarColor = bg
            @Suppress("DEPRECATION")
            window.navigationBarColor = bg
        }
        if (Build.VERSION.SDK_INT >= 30) {
            val mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            window.insetsController?.setSystemBarsAppearance(if (night) 0 else mask, mask)
        } else {
            @Suppress("DEPRECATION")
            window.decorView.systemUiVisibility =
                if (night) 0 else View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applySystemBars()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        val q = linkQuery(intent)
        // Any app or web page can open such a link, so the page only fills in its form with it.
        if (q.isNotEmpty()) web.evaluateJavascript("window.onPairingLink(${JSONObject.quote(intent.data.toString())})", null)
    }

    /** A pairing link opened from outside (e.g. a QR code scanned with the camera app). */
    private fun linkQuery(intent: Intent?): String {
        val data: Uri = intent?.data ?: return ""
        return if (data.scheme == "crosswire") "?link=" + Uri.encode(data.toString()) else ""
    }

    private fun openPrivacyPolicy() {
        runCatching { startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(PRIVACY_URL))) }
            .onFailure { Toast.makeText(this, "No browser found. The address is $PRIVACY_URL", Toast.LENGTH_LONG).show() }
    }

    private fun isOwnPage(url: Uri): Boolean =
        url.scheme == "https" && url.host == WebViewAssetLoader.DEFAULT_DOMAIN

    private fun handleWebPermission(request: PermissionRequest) {
        if (!isOwnPage(request.origin)) {
            request.deny()
            return
        }
        val needed = mutableListOf<String>()
        for (r in request.resources) {
            when (r) {
                PermissionRequest.RESOURCE_AUDIO_CAPTURE -> needed += Manifest.permission.RECORD_AUDIO
                PermissionRequest.RESOURCE_VIDEO_CAPTURE -> needed += Manifest.permission.CAMERA
            }
        }
        val missing = needed.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
        if (missing.isEmpty()) {
            request.grant(request.resources)
        } else {
            pendingRequest?.deny()
            pendingRequest = request
            requestPermissions(missing.toTypedArray(), REQ_MEDIA)
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQ_MEDIA) return
        val request = pendingRequest ?: return
        pendingRequest = null
        if (grantResults.isNotEmpty() && grantResults.all { it == PackageManager.PERMISSION_GRANTED }) {
            request.grant(request.resources)
        } else {
            request.deny()
        }
    }

    override fun onDestroy() {
        StreamState.listener = null
        StreamState.streaming = false
        StreamState.changed(this)
        stopService(Intent(this, StreamService::class.java))
        web.destroy()
        super.onDestroy()
    }

    /** Back goes to the page's own history first; at the start of it the app moves to the background. */
    private fun goBackInPage() {
        if (web.canGoBack()) web.goBack() else moveTaskToBack(true)
    }

    // Lint wants AndroidX's dispatcher; the platform callback registered in onCreate already covers Android 13+, and this
    // override covers the phones below it, so the warning does not apply.
    @SuppressLint("GestureBackNavigation")
    @Deprecated("Used below Android 13; newer versions use the callback registered in onCreate")
    override fun onBackPressed() = goBackInPage()

    /** Functions the page can call as `window.Android.*`. */
    inner class Bridge {
        @JavascriptInterface
        fun deviceName(): String = "${Build.MANUFACTURER.replaceFirstChar { it.uppercase() }} ${Build.MODEL}"

        /**
         * The frame rate ranges of the first front and back camera, e.g. `{"user":[[15,30],[30,30]],"environment":...}`.
         * The page picks its frame rate with them (`cameraRate` in app.js). Reading them does not open the camera.
         */
        @JavascriptInterface
        fun cameraRates(): String {
            val out = JSONObject()
            runCatching {
                val cameras = getSystemService(CameraManager::class.java)
                for (id in cameras.cameraIdList) {
                    val c = cameras.getCameraCharacteristics(id)
                    val facing = when (c.get(CameraCharacteristics.LENS_FACING)) {
                        CameraCharacteristics.LENS_FACING_FRONT -> "user"
                        CameraCharacteristics.LENS_FACING_BACK -> "environment"
                        else -> continue
                    }
                    if (out.has(facing)) continue
                    val ranges = c.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES) ?: continue
                    // Some old phones count in thousandths.
                    val unit = if (ranges.any { it.upper > 1000 }) 1000 else 1
                    out.put(facing, JSONArray(ranges.map { JSONArray(listOf(it.lower / unit, it.upper / unit)) }))
                }
            }
            return out.toString()
        }

        @JavascriptInterface
        fun setStreaming(on: Boolean) {
            runOnUiThread {
                StreamState.streaming = on
                StreamState.changed(this@MainActivity)
                val i = Intent(this@MainActivity, StreamService::class.java)
                if (on) startForegroundService(i) else stopService(i)
            }
        }

        @JavascriptInterface
        fun setRotation(on: Boolean) = runOnUiThread { allowRotation(on) }

        /** Whether the phone sends its microphone, and whether it is muted: for the notification and the tile. */
        @JavascriptInterface
        fun setMicState(hasMic: Boolean, muted: Boolean) {
            runOnUiThread {
                StreamState.hasMic = hasMic
                StreamState.muted = muted
                StreamState.changed(this@MainActivity)
                if (StreamState.streaming) {
                    startService(Intent(this@MainActivity, StreamService::class.java).setAction(StreamService.ACTION_UPDATE))
                }
            }
        }

        @JavascriptInterface
        fun scanQr() {
            runOnUiThread {
                val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
                val scanner = GmsBarcodeScanning.getClient(this@MainActivity, options)
                scanner.startScan()
                    .addOnSuccessListener { code ->
                        val text = code.rawValue ?: return@addOnSuccessListener
                        web.evaluateJavascript("window.onQrScanned(${JSONObject.quote(text)})", null)
                    }
                    .addOnFailureListener { e ->
                        // The scanner module downloads on first use; say so instead of failing silently.
                        Toast.makeText(
                            this@MainActivity,
                            "QR scanner not ready (${e.message ?: "unknown"}). You can type the address and code instead.",
                            Toast.LENGTH_LONG,
                        ).show()
                        runCatching {
                            ModuleInstall.getClient(this@MainActivity).installModules(
                                ModuleInstallRequest.newBuilder().addApi(scanner).build()
                            )
                        }
                    }
            }
        }
    }

    companion object {
        private const val START_URL = "https://appassets.androidplatform.net/index.html"
        private const val PRIVACY_URL = "https://kef-crosswire.com/privacy.html"
        private const val REQ_MEDIA = 1
        private const val REQ_NOTIFICATIONS = 2
    }
}
