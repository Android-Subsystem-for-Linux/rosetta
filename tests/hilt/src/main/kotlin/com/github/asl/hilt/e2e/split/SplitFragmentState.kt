package com.github.asl.hilt.e2e.split

import dagger.hilt.android.scopes.FragmentScoped
import javax.inject.Inject

@FragmentScoped
class SplitFragmentState @Inject constructor() {
    val id: String = "split-fragment-${System.identityHashCode(this)}"
}
