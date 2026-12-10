package com.github.rosetta.worker.parcel;

import com.github.rosetta.worker.parcel.IAsyncCancel;
import com.github.rosetta.worker.parcel.ParcelableBox;

oneway interface IAsyncReplyChannel {
    void onCancelToken(IAsyncCancel token);
    void onResult(in ParcelableBox result);
    void onError(int kind, String message);
}
