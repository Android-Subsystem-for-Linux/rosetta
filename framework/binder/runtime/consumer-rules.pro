# Keep CREATOR fields on Parcelables read via BinderRpc.readTyped (direct CREATOR lookup).
-keepclassmembers class * implements android.os.Parcelable {
    public static final android.os.Parcelable$Creator CREATOR;
}
