// Background audiobook playback: a media-playback foreground service that keeps EchoBook running
// with the screen off, with a media notification and lock-screen controls (a MediaSession), audio
// focus (pause for a call, lower the volume for a navigation prompt) and a pause when headphones
// are unplugged.
//
// It plays nothing itself: the player is in Rust. Rust calls update() with what is playing, and
// drains poll() for the user's commands ("play", "pause", "toggle", "back", "forward",
// "next_chapter", "previous_chapter", "seek:<ms>") and the system's ("pause_transient", "duck",
// "focus_gained"). See echobook_player::remote for what each one does.
package com.sepiidae.echobook;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import java.util.concurrent.ConcurrentLinkedQueue;

public final class PlaybackService extends Service {
    private static final String TAG = "EchoBook";
    private static final String CHANNEL = "playback";
    private static final int ID = 1;
    private static final String ACTION = "com.sepiidae.echobook.COMMAND";

    private static final ConcurrentLinkedQueue<String> commands = new ConcurrentLinkedQueue<>();
    private static final Handler main = new Handler(Looper.getMainLooper());
    private static volatile PlaybackService running;

    // What Rust last reported.
    private static volatile String title = "EchoBook";
    private static volatile String subtitle = "";
    private static volatile boolean playing;
    private static volatile long positionMs;
    private static volatile long durationMs;
    private static volatile float speed = 1f;

    private MediaSession session;
    private AudioManager audio;
    private AudioFocusRequest focus;
    private boolean hasFocus;
    /** Focus was lost for a while (a call): keep the request so it comes back. */
    private boolean transientLoss;
    private boolean noisyRegistered;

    private final BroadcastReceiver noisy = new BroadcastReceiver() {
        @Override
        public void onReceive(Context c, Intent i) {
            if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(i.getAction())) {
                commands.add("pause");
            }
        }
    };

    private final AudioManager.OnAudioFocusChangeListener focusListener = change -> {
        switch (change) {
            case AudioManager.AUDIOFOCUS_LOSS:
                transientLoss = false;
                abandonFocus();
                commands.add("pause");
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
                transientLoss = true;
                commands.add("pause_transient");
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK:
                transientLoss = true;
                commands.add("duck");
                break;
            case AudioManager.AUDIOFOCUS_GAIN:
                transientLoss = false;
                commands.add("focus_gained");
                break;
            default:
                break;
        }
    };

    /** Called from Rust: the next command, or null. */
    public static String poll() {
        return commands.poll();
    }

    /**
     * Called from Rust whenever what is playing changes (and now and then while it plays). Starts
     * the service the first time.
     */
    public static void update(Context ctx, String newTitle, String newSubtitle, boolean isPlaying, long position, long duration, float newSpeed) {
        title = newTitle;
        subtitle = newSubtitle;
        playing = isPlaying;
        positionMs = position;
        durationMs = duration;
        speed = newSpeed;
        PlaybackService s = running;
        if (s != null) {
            main.post(s::refresh);
        } else {
            try {
                ctx.startForegroundService(new Intent(ctx, PlaybackService.class));
            } catch (Exception e) {
                // Android doesn't allow starting one from the background; the next update from the
                // foreground will.
                Log.w(TAG, "can't start the playback service", e);
            }
        }
    }

    /** Called from Rust when the player closes. */
    public static void stop(Context ctx) {
        playing = false;
        ctx.stopService(new Intent(ctx, PlaybackService.class));
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        audio = getSystemService(AudioManager.class);
        getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel(CHANNEL, "Playback", NotificationManager.IMPORTANCE_LOW));
        session = new MediaSession(this, "EchoBook");
        session.setCallback(new MediaSession.Callback() {
            @Override public void onPlay() { commands.add("play"); }
            @Override public void onPause() { commands.add("pause"); }
            @Override public void onStop() { commands.add("pause"); }
            @Override public void onSkipToNext() { commands.add("next_chapter"); }
            @Override public void onSkipToPrevious() { commands.add("previous_chapter"); }
            @Override public void onFastForward() { commands.add("forward"); }
            @Override public void onRewind() { commands.add("back"); }
            @Override public void onSeekTo(long ms) { commands.add("seek:" + ms); }
        });
        Intent open = getPackageManager().getLaunchIntentForPackage(getPackageName());
        if (open != null) {
            session.setSessionActivity(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT));
        }
        session.setActive(true);
        AudioAttributes attrs = new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                .build();
        // Speech isn't ducked by the system: we get AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK and lower the
        // volume ourselves.
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(attrs)
                .setWillPauseWhenDucked(false)
                .setOnAudioFocusChangeListener(focusListener, main)
                .build();
        running = this;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && ACTION.equals(intent.getAction())) {
            String cmd = intent.getStringExtra("cmd");
            if (cmd != null) {
                commands.add(cmd);
            }
        }
        Notification n = notification();
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
        } else {
            startForeground(ID, n);
        }
        refresh();
        return START_NOT_STICKY;
    }

    /** Bring the session, notification, focus and noisy receiver in line with what Rust said. */
    private void refresh() {
        if (session == null) {
            return;
        }
        long actions = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE
                | PlaybackState.ACTION_SKIP_TO_NEXT | PlaybackState.ACTION_SKIP_TO_PREVIOUS
                | PlaybackState.ACTION_FAST_FORWARD | PlaybackState.ACTION_REWIND | PlaybackState.ACTION_SEEK_TO;
        session.setPlaybackState(new PlaybackState.Builder()
                .setActions(actions)
                .setState(playing ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED,
                        positionMs, playing ? speed : 0f, SystemClock.elapsedRealtime())
                .build());
        session.setMetadata(new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, title)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, subtitle)
                .putLong(MediaMetadata.METADATA_KEY_DURATION, durationMs)
                .build());
        if (playing) {
            if (!hasFocus) {
                int r = audio.requestAudioFocus(focus);
                hasFocus = r != AudioManager.AUDIOFOCUS_REQUEST_FAILED;
                if (!hasFocus) {
                    // A call is going on.
                    commands.add("pause");
                }
            }
            if (!noisyRegistered) {
                registerReceiver(noisy, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
                noisyRegistered = true;
            }
        } else {
            if (!transientLoss) {
                abandonFocus();
            }
            if (noisyRegistered) {
                unregisterReceiver(noisy);
                noisyRegistered = false;
            }
        }
        getSystemService(NotificationManager.class).notify(ID, notification());
    }

    private void abandonFocus() {
        if (hasFocus) {
            audio.abandonAudioFocusRequest(focus);
            hasFocus = false;
        }
    }

    private Notification.Action action(int icon, String label, String cmd, int code) {
        Intent i = new Intent(this, PlaybackService.class).setAction(ACTION).putExtra("cmd", cmd);
        PendingIntent p = PendingIntent.getService(this, code, i, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        return new Notification.Action.Builder(android.graphics.drawable.Icon.createWithResource(this, icon), label, p).build();
    }

    private Notification notification() {
        Notification.Builder b = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_media_play)
                .setContentTitle(title)
                .setContentText(subtitle)
                .setOngoing(playing)
                .setShowWhen(false)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setCategory(Notification.CATEGORY_TRANSPORT)
                .addAction(action(android.R.drawable.ic_media_rew, "Back 30 seconds", "back", 1))
                .addAction(playing
                        ? action(android.R.drawable.ic_media_pause, "Pause", "pause", 2)
                        : action(android.R.drawable.ic_media_play, "Play", "play", 2))
                .addAction(action(android.R.drawable.ic_media_ff, "Forward 30 seconds", "forward", 3))
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(session.getSessionToken())
                        .setShowActionsInCompactView(0, 1, 2));
        if (session.getController().getSessionActivity() != null) {
            b.setContentIntent(session.getController().getSessionActivity());
        }
        return b.build();
    }

    @Override
    public void onDestroy() {
        running = null;
        abandonFocus();
        if (noisyRegistered) {
            unregisterReceiver(noisy);
            noisyRegistered = false;
        }
        if (session != null) {
            session.setActive(false);
            session.release();
            session = null;
        }
        commands.clear();
        super.onDestroy();
    }
}
