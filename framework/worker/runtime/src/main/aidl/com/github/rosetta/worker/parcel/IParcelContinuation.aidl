package com.github.rosetta.worker.parcel;

import com.github.rosetta.worker.parcel.IAsyncCancel;
import com.github.rosetta.worker.parcel.ParcelResult;

oneway interface IParcelContinuation {
    void onCancelToken(IAsyncCancel token);
    void onResume(in ParcelResult result);
}
