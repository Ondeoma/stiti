package stiti.auth

/** stiti の API トークン（見分けやすいよう stiti_ で始める）. */
object ApiTokens extends sbirds.auth.ApiKeys("stiti_")

/** 端末のトークン（stitid_ で始める. 端末の登録で 1 回だけ渡す）. */
object DeviceTokens extends sbirds.auth.ApiKeys("stitid_")
