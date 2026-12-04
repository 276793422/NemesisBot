package com.nemesisbot.android;

import android.annotation.SuppressLint;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.ProgressBar;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.fragment.app.Fragment;

import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.FileInputStream;
import java.io.InputStreamReader;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;

/**
 * Page 2: WebView displaying the NemesisBot Dashboard.
 * Auto-injects auth token from config, hides controls once loaded.
 */
public class DashboardFragment extends Fragment {
    private static final String TAG = "DashboardFragment";

    private WebView webView;
    private ProgressBar loading;
    private TextView tvError;
    private Button btnRefresh;
    private View loadingContainer;
    private Handler handler;
    private String discoveredPort = null;
    private String authToken = null;
    private boolean webViewLoaded = false;
    private Thread pollThread = null;
    private volatile boolean stopPolling = false;

    @Nullable
    @Override
    public View onCreateView(@NonNull LayoutInflater inflater, @Nullable ViewGroup container,
                             @Nullable Bundle savedInstanceState) {
        return inflater.inflate(R.layout.fragment_dashboard, container, false);
    }

    @Override
    public void onViewCreated(@NonNull View view, @Nullable Bundle savedInstanceState) {
        super.onViewCreated(view, savedInstanceState);

        webView = view.findViewById(R.id.webview);
        loading = view.findViewById(R.id.loading);
        tvError = view.findViewById(R.id.tv_error);
        btnRefresh = view.findViewById(R.id.btn_refresh);
        loadingContainer = view.findViewById(R.id.loading_container);

        handler = new Handler(Looper.getMainLooper());
        setupWebView();

        btnRefresh.setOnClickListener(v -> {
            Log.d(TAG, "Manual refresh triggered");
            webViewLoaded = false;
            tvError.setVisibility(View.GONE);
            loading.setVisibility(View.VISIBLE);
            loadingContainer.setVisibility(View.VISIBLE);
            webView.setVisibility(View.GONE);
            startPolling();
        });
    }

    @SuppressLint("SetJavaScriptEnabled")
    private void setupWebView() {
        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setMediaPlaybackRequiresUserGesture(false);
        settings.setSupportZoom(true);
        settings.setBuiltInZoomControls(true);
        settings.setDisplayZoomControls(false);

        webView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                String host = request.getUrl().getHost();
                if (host != null && (host.equals("127.0.0.1") || host.equals("localhost"))) {
                    return false;
                }
                return true;
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                super.onPageFinished(view, url);
                webViewLoaded = true;
                // Hide all loading UI, show only WebView
                loadingContainer.setVisibility(View.GONE);
                webView.setVisibility(View.VISIBLE);
                // S5 同类补齐：loadUrl URL 含 #__dashboard_token，logcat 同样剥除 # 后。
                Log.i(TAG, "Dashboard loaded: " + redactUrlHash(url));
            }

            @Override
            public void onReceivedError(WebView view, int errorCode, String description, String failingUrl) {
                super.onReceivedError(view, errorCode, description, failingUrl);
                if (!webViewLoaded) {
                    tvError.setText("Load failed: " + description + "\nTap Refresh to retry");
                    tvError.setVisibility(View.VISIBLE);
                    loading.setVisibility(View.GONE);
                }
            }
        });
    }

    private void startPolling() {
        stopPolling = true;
        if (pollThread != null) {
            pollThread.interrupt();
        }

        stopPolling = false;
        pollThread = new Thread(() -> {
            // Read port and auth token from config
            String port = "49000";
            String token = null;
            if (isAdded()) {
                try {
                    BinaryManager bm = new BinaryManager(requireContext());
                    String[] result = readWebConfigFromConfig(bm);
                    if (result[0] != null) port = result[0];
                    token = result[1];
                } catch (Exception e) {
                    Log.w(TAG, "Failed to read config: " + e.getMessage());
                }
            }
            final String finalPort = port;
            discoveredPort = finalPort;
            authToken = token;
            Log.d(TAG, "Polling port=" + finalPort + " token=" + (token != null ? "yes" : "no"));

            int attempts = 0;
            while (!stopPolling && attempts < 60) {
                if (!isAdded()) return;

                try {
                    URL url = new URL("http://127.0.0.1:" + finalPort + "/");
                    HttpURLConnection conn = (HttpURLConnection) url.openConnection();
                    conn.setConnectTimeout(1000);
                    conn.setReadTimeout(2000);
                    conn.setRequestMethod("GET");

                    int code = conn.getResponseCode();
                    conn.disconnect();

                    if (code > 0) {
                        Log.i(TAG, "Gateway ready! code=" + code);
                        if (isAdded()) {
                            handler.post(() -> loadDashboard());
                        }
                        return;
                    }
                } catch (Exception ignored) {}

                attempts++;
                try { Thread.sleep(1000); } catch (InterruptedException e) { return; }
            }

            if (!stopPolling && isAdded()) {
                final String errMsg = "Bot not running on port " + finalPort + "\nStart Bot then tap Refresh";
                handler.post(() -> {
                    tvError.setText(errMsg);
                    tvError.setVisibility(View.VISIBLE);
                    loading.setVisibility(View.GONE);
                });
            }
        }, "health-poll");
        pollThread.start();
    }

    /**
     * S5 单一真相源：剥除 URL hash 片段（含 #__dashboard_token）再写 logcat。
     */
    private static String redactUrlHash(String url) {
        if (url == null) return "";
        int hashIdx = url.indexOf('#');
        return hashIdx >= 0 ? url.substring(0, hashIdx) + "#<redacted>" : url;
    }

    /**
     * Read both web port and auth_token from config.json via JSONObject.
     * S11：替代旧 indexOf(",") 手刮，杜绝对象末字段截断或全局跨段误匹配；
     * S5 同类补齐：不再把 auth_token 明文打进 logcat。
     * Returns [port, authToken].
     */
    private String[] readWebConfigFromConfig(BinaryManager bm) {
        String port = null;
        String token = null;
        try {
            java.io.File configFile = bm.getConfigFile();
            if (!configFile.exists()) return new String[]{null, null};

            StringBuilder sb = new StringBuilder();
            try (BufferedReader reader = new BufferedReader(
                    new InputStreamReader(new FileInputStream(configFile), StandardCharsets.UTF_8))) {
                String line;
                while ((line = reader.readLine()) != null) {
                    sb.append(line).append('\n');
                }
            }

            JSONObject root = new JSONObject(sb.toString());
            JSONObject channels = root.optJSONObject("channels");
            JSONObject web = channels != null ? channels.optJSONObject("web") : null;
            if (web != null) {
                if (web.has("port") && !web.isNull("port")) {
                    String rawPort = String.valueOf(web.get("port")).trim();
                    if (!rawPort.isEmpty()) {
                        port = rawPort;
                    }
                }
                String rawToken = web.optString("auth_token", "").trim();
                if (!rawToken.isEmpty()) {
                    token = rawToken;
                }
                Log.d(TAG, "Parsed web config: port=" + port + ", hasToken=" + (token != null));
            }
        } catch (Exception e) {
            Log.w(TAG, "Failed to read config: " + e.getMessage());
        }
        return new String[]{port, token};
    }

    private void loadDashboard() {
        String port = discoveredPort != null ? discoveredPort : "49000";
        String url = "http://127.0.0.1:" + port + "/";
        // Inject auth token via URL hash so the frontend auto-logins
        if (authToken != null && !authToken.isEmpty()) {
            url += "#__dashboard_token=" + authToken;
        }
        // S5（2026-10-14 审计）：token 在 URL hash 里——整条打进 logcat 会
        // 进共享缓冲（adb logcat / bug report 可读）。日志只留 # 之前的部分。
        Log.i(TAG, "Loading dashboard: " + redactUrlHash(url));
        tvError.setVisibility(View.GONE);
        loading.setVisibility(View.VISIBLE);
        webView.setVisibility(View.VISIBLE);
        webView.loadUrl(url);
    }

    @Override
    public void onResume() {
        super.onResume();
        if (!webViewLoaded) {
            tvError.setVisibility(View.GONE);
            loading.setVisibility(View.VISIBLE);
            startPolling();
        } else if (webView != null) {
            webView.reload();
        }
    }

    @Override
    public void onPause() {
        super.onPause();
        stopPolling = true;
    }

    @Override
    public void onDestroyView() {
        stopPolling = true;
        if (webView != null) {
            webView.destroy();
        }
        super.onDestroyView();
    }
}
