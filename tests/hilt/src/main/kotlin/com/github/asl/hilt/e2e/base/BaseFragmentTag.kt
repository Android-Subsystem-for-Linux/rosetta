package com.github.asl.hilt.e2e.base

import dagger.hilt.android.scopes.FragmentScoped
import javax.inject.Inject

@FragmentScoped
class BaseFragmentTag @Inject constructor() {
    val id: String = "base-fragment-${System.identityHashCode(this)}"
}
