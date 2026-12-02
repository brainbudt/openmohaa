uniform sampler2D u_DiffuseMap;
#ifdef USE_NEXTBUNDLE
uniform sampler2D u_LightMap;
uniform int u_BundleAdd;
varying vec2 var_BundleTex;
#endif

uniform int       u_AlphaTest;
uniform float     u_AlphaThreshold;

varying vec2      var_DiffuseTex;

varying vec4      var_Color;


void main()
{
	vec4 color  = texture2D(u_DiffuseMap, var_DiffuseTex);

	color *= var_Color;
#ifdef USE_NEXTBUNDLE
	vec4 second = texture2D(u_LightMap, var_BundleTex);
	color.rgb = u_BundleAdd != 0 ? min(color.rgb + second.rgb, vec3(1.0)) : color.rgb * second.rgb;
	color.a *= second.a;
#endif
	float alpha = color.a;
	if (u_AlphaTest == 1)
	{
		if (alpha == 0.0)
			discard;
	}
	else if (u_AlphaTest == 2)
	{
		if (alpha >= u_AlphaThreshold)
			discard;
	}
	else if (u_AlphaTest == 3)
	{
		if (alpha < u_AlphaThreshold)
			discard;
	}
	
	gl_FragColor = color;
}
