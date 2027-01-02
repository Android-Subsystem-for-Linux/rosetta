package com.github.asl.hilt

import android.app.Activity
import android.app.Service
import android.content.Context
import android.view.View
import androidx.fragment.app.Fragment

/**
 * Accessors for Split-owned `@EntryPoint` interfaces across all 7 Hilt Android component tiers.
 * Resolves against the same lifecycle-bound Split component instances used for `@AndroidEntryPoint`
 * injection, and falls back to Hilt's base component when the requested entry point is owned by
 * base.
 */
object FeatureEntryPoints {
    @JvmStatic
    fun <T : Any> fromApplication(context: Context, entryPoint: Class<T>): T =
        FeatureHiltBridge.resolveApplicationEntryPoint(context, entryPoint)

    inline fun <reified T : Any> fromApplication(context: Context): T =
        fromApplication(context, T::class.java)

    @JvmStatic
    fun <T : Any> fromActivity(activity: Activity, entryPoint: Class<T>): T =
        FeatureHiltBridge.resolveActivityEntryPoint(activity, entryPoint)

    inline fun <reified T : Any> fromActivity(activity: Activity): T =
        fromActivity(activity, T::class.java)

    @JvmStatic
    fun <T : Any> fromFragment(fragment: Fragment, entryPoint: Class<T>): T =
        FeatureHiltBridge.resolveFragmentEntryPoint(fragment, entryPoint)

    inline fun <reified T : Any> fromFragment(fragment: Fragment): T =
        fromFragment(fragment, T::class.java)

    @JvmStatic
    fun <T : Any> fromView(view: View, entryPoint: Class<T>): T =
        FeatureHiltBridge.resolveViewEntryPoint(view, entryPoint)

    inline fun <reified T : Any> fromView(view: View): T = fromView(view, T::class.java)

    @JvmStatic
    fun <T : Any> fromService(service: Service, entryPoint: Class<T>): T =
        FeatureHiltBridge.resolveServiceEntryPoint(service, entryPoint)

    inline fun <reified T : Any> fromService(service: Service): T =
        fromService(service, T::class.java)
}
